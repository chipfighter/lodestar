//! What the agent platforms other than Claude Code share: finding a platform's program and running
//! it, finding skills on disk and reading their frontmatter, and saving a platform's settings file
//! the way Lodestar does for every one of them: from what the file holds right then, with a backup
//! of the first version it changes, written whole, and started over if someone saved it meanwhile.

use std::{
    collections::BTreeSet,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use serde_json::{json, Value};
use yaml_rust2::{Yaml, YamlLoader};

/// Windows: start a program with no console window of its own.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub fn env_value(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|value| value.trim().to_string()).filter(|value| !value.is_empty())
}

pub fn user_home() -> Option<PathBuf> {
    env_value("USERPROFILE").or_else(|| env_value("HOME")).map(PathBuf::from)
}

/// A path as a person writes it in a settings file: `~` at its start stands for the home folder.
pub fn expand_home(path: &str) -> Option<PathBuf> {
    let path = path.trim();
    if path.is_empty() {
        return None;
    }
    if path == "~" {
        return user_home();
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return user_home().map(|home| home.join(rest));
    }
    Some(PathBuf::from(path))
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|since| since.as_millis() as u64).unwrap_or(0)
}

/// How a platform's program is started: the program, and the arguments before the platform's own.
#[derive(Debug, Clone)]
pub struct Launcher {
    pub program: PathBuf,
    pub args: Vec<String>,
}

impl Launcher {
    pub fn direct(program: PathBuf) -> Self {
        Launcher { program, args: vec![] }
    }

    /// An npm-style `.cmd` shim, run through cmd.exe.
    pub fn shim(shim: &Path) -> Self {
        Launcher { program: PathBuf::from("cmd.exe"), args: vec!["/D".into(), "/C".into(), shim.to_string_lossy().into_owned()] }
    }

    /// The path a person would recognize: the shim's where there is one, else the program's.
    pub fn shown(&self) -> String {
        self.args.last().cloned().unwrap_or_else(|| self.program.to_string_lossy().into_owned())
    }
}

/// `name` on PATH: its program (`name.exe` on Windows, `name` elsewhere), else its npm-style `.cmd`
/// shim, which `direct` may turn into the program the shim starts (the folder holding the shim is
/// given). The folders of `extra` are looked in after PATH's.
pub fn on_path(name: &str, extra: &[PathBuf], direct: &dyn Fn(&Path) -> Option<Launcher>) -> Option<Launcher> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect()).unwrap_or_default();
    dirs.extend(extra.iter().cloned());
    for dir in dirs {
        let exe = dir.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() });
        if exe.is_file() {
            return Some(Launcher::direct(exe));
        }
        let shim = dir.join(format!("{name}.cmd"));
        if cfg!(windows) && shim.is_file() {
            return Some(direct(&dir).unwrap_or_else(|| Launcher::shim(&shim)));
        }
    }
    None
}

/// Runs the program with `args` in `cwd` and answers what it printed, within `patience`.
pub fn run(launcher: &Launcher, args: &[&str], cwd: Option<&Path>, patience: Duration) -> Result<String, String> {
    let mut command = Command::new(&launcher.program);
    command.args(&launcher.args).args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = cwd.filter(|dir| dir.is_dir()) {
        command.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = command.spawn().map_err(|error| format!("{} could not be started ({error})", launcher.shown()))?;
    let mut stdout = child.stdout.take().ok_or("its output could not be read")?;
    let mut stderr = child.stderr.take().ok_or("its output could not be read")?;
    let (sender, receiver) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        let _ = sender.send(bytes);
    });
    let (err_sender, err_receiver) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stderr.read_to_end(&mut bytes);
        let _ = err_sender.send(bytes);
    });
    let deadline = Instant::now() + patience;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                kill_tree(&mut child);
                return Err(format!("{} took too long to answer", launcher.shown()));
            }
        }
    };
    let out = receiver.recv_timeout(Duration::from_secs(5)).unwrap_or_default();
    let text = String::from_utf8_lossy(&out).into_owned();
    if !status.success() && text.trim().is_empty() {
        let err = err_receiver.recv_timeout(Duration::from_secs(2)).unwrap_or_default();
        let err = String::from_utf8_lossy(&err);
        let last = err.lines().map(str::trim).filter(|line| !line.is_empty()).last().unwrap_or("no message");
        return Err(format!("{} failed: {}", launcher.shown(), last.chars().take(200).collect::<String>()));
    }
    Ok(text)
}

/// Stops a program and what it started (a shim's cmd.exe starts the real program).
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let _ = Command::new("taskkill")
            .args(["/PID", &child.id().to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// The JSON a program printed, from its first `start` character (`{` or `[`) on; text after it is ignored.
pub fn json_in(text: &str, start: char) -> Result<Value, String> {
    let at = text.find(start).ok_or("it printed no list")?;
    let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
    match values.next() {
        Some(Ok(value)) => Ok(value),
        Some(Err(error)) => Err(format!("its list could not be read ({error})")),
        None => Err("it printed no list".into()),
    }
}

// Skills on disk.

/// A skill found on disk: its folder, its SKILL.md, and the folders from the root down to it.
#[derive(Debug, Clone)]
pub struct Found {
    pub dir: PathBuf,
    pub file: PathBuf,
    pub parts: Vec<String>,
}

/// The skills under `root`: every folder holding a SKILL.md, the root itself included, at most
/// `depth` folders down. A skill's own folders aren't searched, and neither are those `skip` names.
pub fn find_skills(root: &Path, depth: usize, skip: &dyn Fn(&str) -> bool) -> Vec<Found> {
    fn walk(dir: &Path, parts: &mut Vec<String>, depth: usize, skip: &dyn Fn(&str) -> bool, found: &mut Vec<Found>) {
        let file = dir.join("SKILL.md");
        if file.is_file() {
            found.push(Found { dir: dir.to_path_buf(), file, parts: parts.clone() });
            return;
        }
        if parts.len() >= depth {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else { return };
        let mut children: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                // A symlinked skill folder counts: metadata follows the link.
                let is_dir = fs::metadata(entry.path()).map(|meta| meta.is_dir()).unwrap_or(false);
                (is_dir && !skip(&name)).then(|| (name, entry.path()))
            })
            .collect();
        children.sort();
        for (name, path) in children {
            parts.push(name);
            walk(&path, parts, depth, skip, found);
            parts.pop();
        }
    }
    let mut found = Vec::new();
    if root.is_dir() {
        walk(root, &mut Vec::new(), depth, skip, &mut found);
    }
    found
}

/// A SKILL.md's frontmatter: its name and description, and the whole of it.
#[derive(Debug, Clone)]
pub struct Front {
    pub name: Option<String>,
    pub description: Option<String>,
    pub doc: Yaml,
}

impl Front {
    pub fn flag(&self, key: &str) -> bool {
        matches!(&self.doc[key], Yaml::Boolean(true)) || matches!(&self.doc[key], Yaml::String(text) if text.eq_ignore_ascii_case("true"))
    }

    /// A list of strings, or one string, under `key`.
    pub fn strings(&self, key: &str) -> Vec<String> {
        match &self.doc[key] {
            Yaml::Array(items) => items.iter().filter_map(|item| scalar_text(item)).collect(),
            other => scalar_text(other).into_iter().collect(),
        }
    }
}

/// A scalar's text, as a person reads it.
pub fn scalar_text(value: &Yaml) -> Option<String> {
    match value {
        Yaml::String(text) | Yaml::Real(text) => Some(text.clone()),
        Yaml::Integer(number) => Some(number.to_string()),
        Yaml::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// The frontmatter at the top of a SKILL.md, between its `---` lines; None where there is none.
pub fn frontmatter(file: &Path) -> Option<Front> {
    let mut text = String::new();
    fs::File::open(file).ok()?.take(512 * 1024).read_to_string(&mut text).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut lines = text.split_inclusive('\n');
    if lines.next()?.trim_end() != "---" {
        return None;
    }
    let mut header = String::new();
    let mut is_closed = false;
    for line in lines {
        let bare = line.trim_end();
        if bare == "---" || bare == "..." {
            is_closed = true;
            break;
        }
        header.push_str(line);
    }
    if !is_closed {
        return None;
    }
    let doc = YamlLoader::load_from_str(&header).ok()?.into_iter().next().unwrap_or(Yaml::Null);
    if !matches!(doc, Yaml::Hash(_)) {
        return None;
    }
    let text_of = |key: &str| scalar_text(&doc[key]).map(|value| value.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|value| !value.is_empty());
    Some(Front { name: text_of("name"), description: text_of("description"), doc })
}

/// Whether a skill that names the systems it runs on (`platforms: [macos]`) runs on this one.
pub fn runs_here(systems: &[String]) -> bool {
    if systems.is_empty() {
        return true;
    }
    let here: &[&str] = if cfg!(windows) {
        &["windows", "win32", "win"]
    } else if cfg!(target_os = "macos") {
        &["macos", "darwin", "mac", "osx"]
    } else {
        &["linux"]
    };
    systems.iter().any(|one| here.contains(&one.trim().to_ascii_lowercase().as_str()))
}

/// A skill as Lodestar's pages take it from a platform other than Codex: `kind` is `own` (installed
/// on its own), `builtin` (came with the platform) or `group` (came with `group`: an extension, a
/// category folder).
pub fn listed(name: &str, description: Option<&str>, path: Option<&Path>, kind: &str, group: Option<&str>, enabled: bool) -> Value {
    let mut entry = json!({ "name": name, "kind": kind, "enabled": enabled });
    if let Some(text) = description.filter(|text| !text.is_empty()) {
        entry["description"] = json!(text);
    }
    if let Some(path) = path {
        entry["path"] = json!(path.to_string_lossy());
    }
    if let Some(group) = group.filter(|group| !group.is_empty()) {
        entry["group"] = json!(group);
    }
    entry
}

// Saving a platform's settings file.

/// The record of what Lodestar last set for a platform (`<platform>.json` in the data folder): the
/// Agent, the skills it was to switch off, and those it wrote in the platform's settings itself
/// (a skill the person had switched off already isn't written again).
pub fn read_record(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else { return vec![] };
    let Ok(record) = serde_json::from_str::<Value>(&text) else { return vec![] };
    let list = record.get("added").or_else(|| record.get("names"));
    list.and_then(Value::as_array).map(|names| names.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

pub fn write_record(path: &Path, agent: &Option<String>, names: &[String], added: &[String], config: &Path) -> Result<(), String> {
    let noted = json!({
        "version": 1,
        "agent": agent,
        "names": names,
        "added": added,
        "appliedAt": now_ms(),
        "config": config.to_string_lossy(),
    });
    let text = serde_json::to_string_pretty(&noted).map_err(|error| error.to_string())?;
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    crate::write_atomic(path, &format!("{text}\n")).map_err(|error| format!("{file} could not be saved ({error})"))
}

/// Saves `path` after `edit`, which gets the file's text ("" where there is none) and answers the
/// new text and what it wrote. The file is read again right before it is replaced: if it changed
/// meanwhile, the edit starts over from what it holds now. The first version Lodestar changes is
/// kept as `backup`. Answers what `edit` answered, and the backup made this time, if one was.
pub fn save_settings<T>(path: &Path, backup: &Path, edit: &dyn Fn(&str) -> Result<(String, T), String>) -> Result<(T, Option<PathBuf>), String> {
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| "the settings file".into());
    for _ in 0..3 {
        let before = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => String::new(),
            Err(error) => return Err(format!("{file} can't be read ({error})")),
        };
        let (text, made) = edit(&before)?;
        let mut copied = None;
        if text != before {
            if !before.is_empty() && !backup.exists() {
                fs::write(backup, &before).map_err(|error| format!("{file} could not be backed up ({error})"))?;
                copied = Some(backup.to_path_buf());
            }
            if fs::read_to_string(path).unwrap_or_default() != before {
                continue;
            }
            crate::write_atomic(path, &text).map_err(|error| format!("{file} could not be saved ({error})"))?;
        }
        return Ok((made, copied));
    }
    Err(format!("{file} kept changing while Lodestar was saving it; try again"))
}

/// What a switch came to, as the page reads it.
pub fn applied(switched_off: usize, removed: usize, config: &Path, backup: Option<PathBuf>) -> Value {
    json!({
        "switchedOff": switched_off,
        "removed": removed,
        "config": config.to_string_lossy(),
        "backup": backup.map(|path| path.to_string_lossy().into_owned()),
    })
}

/// The names a switch writes: those not written already. `current` is what the settings switch off
/// now, Lodestar's old entries taken out; `wanted` what the Agent leaves out.
pub fn to_add(wanted: &[String], current: &[String], same: &dyn Fn(&str, &str) -> bool) -> Vec<String> {
    let mut seen = BTreeSet::new();
    wanted
        .iter()
        .filter(|name| !current.iter().any(|one| same(one, name)))
        .filter(|name| seen.insert(name.to_string()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lodestar-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn skill(dir: &Path, front: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("SKILL.md"), format!("---\n{front}\n---\n\n# Body\n")).unwrap();
    }

    #[test]
    fn skills_are_found_down_to_their_folder_and_not_inside_it() {
        let root = temp_dir("find");
        skill(&root.join("alpha"), "name: alpha\ndescription: A.");
        skill(&root.join("cat").join("beta"), "name: beta\ndescription: >\n  folded\n  text");
        skill(&root.join("alpha").join("references").join("old"), "name: old");
        skill(&root.join(".archive").join("gone"), "name: gone");
        let found = find_skills(&root, 4, &|name| name.starts_with('.'));
        let parts: Vec<Vec<String>> = found.iter().map(|one| one.parts.clone()).collect();
        assert_eq!(parts, vec![vec!["alpha".to_string()], vec!["cat".to_string(), "beta".to_string()]]);
        let front = frontmatter(&found[1].file).unwrap();
        assert_eq!(front.name.as_deref(), Some("beta"));
        assert_eq!(front.description.as_deref(), Some("folded text"));
        // The root that is itself a skill.
        let one = find_skills(&root.join("alpha"), 1, &|_| false);
        assert_eq!(one.len(), 1);
        assert!(one[0].parts.is_empty());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_file_without_frontmatter_has_none() {
        let root = temp_dir("front");
        fs::write(root.join("SKILL.md"), "# Just text\n").unwrap();
        assert!(frontmatter(&root.join("SKILL.md")).is_none());
        fs::write(root.join("SKILL.md"), "---\nname: [unclosed\n---\n").unwrap();
        assert!(frontmatter(&root.join("SKILL.md")).is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn systems_a_skill_names() {
        assert!(runs_here(&[]));
        assert!(runs_here(&["linux".into(), "macos".into(), "windows".into()]));
        let other = if cfg!(windows) { "macos" } else { "windows" };
        assert!(!runs_here(&[other.into()]));
    }

    #[test]
    fn a_save_backs_up_once_and_writes_only_a_change() {
        let root = temp_dir("save");
        let path = root.join("settings.json");
        let backup = root.join("settings.json.lodestar-backup");
        fs::write(&path, "{}\n").unwrap();
        let (made, copied) = save_settings(&path, &backup, &|text| Ok((format!("{text}// a\n"), 1))).unwrap();
        assert_eq!(made, 1);
        assert_eq!(copied.as_deref(), Some(backup.as_path()));
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{}\n");
        let (_, copied) = save_settings(&path, &backup, &|text| Ok((format!("{text}// b\n"), ()))).unwrap();
        assert!(copied.is_none());
        assert_eq!(fs::read_to_string(&backup).unwrap(), "{}\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "{}\n// a\n// b\n");
        // No change, no write.
        let (_, copied) = save_settings(&path, &backup, &|text| Ok((text.to_string(), ()))).unwrap();
        assert!(copied.is_none());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn names_written_already_are_not_written_again() {
        let same = |a: &str, b: &str| a == b;
        let wanted = vec!["a".to_string(), "b".to_string(), "b".to_string(), "c".to_string()];
        assert_eq!(to_add(&wanted, &["b".to_string()], &same), vec!["a".to_string(), "c".to_string()]);
    }

    #[test]
    fn json_after_other_text_is_read() {
        let value = json_in("warning: something\n[{\"name\":\"a\"}]\ntrailing", '[').unwrap();
        assert_eq!(value[0]["name"], "a");
        assert!(json_in("nothing here", '[').is_err());
    }
}
