//! Gemini CLI, and Qwen Code, which grew out of it: the skills they have, and switching skills off
//! for new sessions by the Agent the person picks in Lodestar.
//!
//! Both read the skills they come with, their extensions' skills, and the person's own: their own
//! skills folder and `~/.agents/skills`, one folder down. They leave out the names
//! `skills.disabled` holds in their settings.json, a JSON file that may have comments. Lodestar
//! adds to that list the skills the Agent leaves out, and takes out only the names it added itself.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::{common, jsonc};

pub struct Cli {
    pub id: &'static str,
    /// The program's name on PATH.
    program: &'static str,
    /// Its npm package, as folders under node_modules.
    package: &'static [&'static str],
    /// Where in its package the skills it comes with are.
    builtin: &'static [&'static str],
    /// An environment variable naming the folder its program is in, to use instead of PATH's.
    override_env: &'static str,
    /// Extensions' skills are named `<extension>:<skill>`.
    prefixes_extensions: bool,
    /// Names in `skills.disabled` match whatever their case.
    ignores_case: bool,
}

pub const GEMINI: Cli = Cli {
    id: "gemini",
    program: "gemini",
    package: &["@google", "gemini-cli"],
    builtin: &["bundle", "builtin"],
    override_env: "LODESTAR_GEMINI",
    prefixes_extensions: false,
    ignores_case: false,
};

pub const QWEN: Cli = Cli {
    id: "qwen",
    program: "qwen",
    package: &["@qwen-code", "qwen-code"],
    builtin: &["bundled"],
    override_env: "LODESTAR_QWEN",
    prefixes_extensions: true,
    ignores_case: true,
};

const SETTINGS: &str = "settings.json";
const BACKUP: &str = "settings.json.lodestar-backup";
const PATH: [&str; 2] = ["skills", "disabled"];

impl Cli {
    /// Its settings folder: Gemini's `.gemini` in GEMINI_CLI_HOME or the home folder; Qwen's QWEN_HOME, else `~/.qwen`.
    pub fn home(&self) -> Option<PathBuf> {
        if self.id == "gemini" {
            let base = common::env_value("GEMINI_CLI_HOME").map(PathBuf::from).or_else(common::user_home)?;
            return Some(base.join(".gemini"));
        }
        common::env_value("QWEN_HOME").and_then(|own| common::expand_home(&own)).or_else(|| common::user_home().map(|home| home.join(".qwen")))
    }

    /// `~/.agents/skills` as it reads it: Gemini's moves with GEMINI_CLI_HOME too.
    fn agents_skills(&self) -> Option<PathBuf> {
        let base = if self.id == "gemini" { common::env_value("GEMINI_CLI_HOME").map(PathBuf::from).or_else(common::user_home) } else { common::user_home() };
        base.map(|base| base.join(".agents").join("skills"))
    }

    /// Its program, and the folder of its package (where the skills it comes with are).
    fn find(&self) -> Option<(String, Option<PathBuf>)> {
        let mut dirs: Vec<PathBuf> = common::env_value(self.override_env).map(PathBuf::from).into_iter().collect();
        dirs.extend(std::env::var_os("PATH").map(|path| std::env::split_paths(&path).collect::<Vec<_>>()).unwrap_or_default());
        if let Some(npm) = common::env_value("APPDATA") {
            dirs.push(PathBuf::from(npm).join("npm"));
        }
        for dir in dirs {
            let names = if cfg!(windows) { vec![format!("{}.cmd", self.program), format!("{}.exe", self.program)] } else { vec![self.program.to_string()] };
            let Some(program) = names.iter().map(|name| dir.join(name)).find(|path| path.is_file()) else { continue };
            // An npm install: `<prefix>/<program>` beside `<prefix>/node_modules`, or `node_modules/.bin`.
            let bases = [Some(dir.join("node_modules")), dir.parent().map(Path::to_path_buf)];
            let package = bases
                .into_iter()
                .flatten()
                .map(|base| self.package.iter().fold(base, |path, part| path.join(part)))
                .find(|path| path.join("package.json").is_file());
            return Some((program.to_string_lossy().into_owned(), package));
        }
        None
    }

    fn same(&self, a: &str, b: &str) -> bool {
        if self.ignores_case {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }

    /// Where it is and where its settings are; null where it isn't installed.
    pub fn info(&self) -> Option<Value> {
        let home = self.home()?;
        let settings = home.join(SETTINGS);
        let program = self.find();
        if program.is_none() && !settings.is_file() {
            return None;
        }
        Some(json!({
            "program": program.map(|(path, _)| path),
            "home": home.to_string_lossy(),
            "config": settings.to_string_lossy(),
        }))
    }

    /// Every skill it lists to the model, lowest tier first; a later skill of the same name takes
    /// an earlier one's place, as in the CLI. Skills only a person can call (`disable-model-invocation`) stay out.
    pub fn skills(&self) -> Result<Value, String> {
        let home = self.home().ok_or("no home folder")?;
        let text = fs::read_to_string(home.join(SETTINGS)).unwrap_or_default();
        let settings = jsonc::value(&text).unwrap_or(Value::Null);
        let disabled: Vec<String> = settings["skills"]["disabled"].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();

        // (folder, kind, group) from the lowest tier up.
        let mut tiers: Vec<(PathBuf, &str, Option<String>)> = Vec::new();
        if let Some(package) = self.find().and_then(|(_, package)| package) {
            tiers.push((self.builtin.iter().fold(package, |path, part| path.join(part)), "builtin", None));
        }
        if let Ok(entries) = fs::read_dir(home.join("extensions")) {
            let mut extensions: Vec<(String, PathBuf)> = entries
                .filter_map(Result::ok)
                .filter(|entry| entry.path().is_dir())
                .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path().join("skills")))
                .collect();
            extensions.sort();
            tiers.extend(extensions.into_iter().map(|(name, dir)| (dir, "group", Some(name))));
        }
        let agents = self.agents_skills();
        let own = Some(home.join("skills"));
        if self.id == "gemini" {
            tiers.extend([own, agents].into_iter().flatten().map(|dir| (dir, "own", None)));
        } else {
            // Qwen: the folders `skills.directories` adds, then `~/.agents/skills`, then its own, which wins.
            let extra = settings["skills"]["directories"].as_array().map(|list| list.iter().filter_map(Value::as_str).filter_map(common::expand_home).collect::<Vec<_>>()).unwrap_or_default();
            tiers.extend(extra.into_iter().map(Some).chain([agents, own]).flatten().map(|dir| (dir, "own", None)));
        }

        let mut list: Vec<(String, Value)> = Vec::new();
        for (dir, kind, group) in tiers {
            for found in common::find_skills(&dir, 1, &|name| name.starts_with('.') || name == "node_modules") {
                let Some(front) = common::frontmatter(&found.file) else { continue };
                if front.flag("disable-model-invocation") {
                    continue;
                }
                let folder = found.dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
                let base = front.name.clone().unwrap_or(folder);
                let name = match (&group, self.prefixes_extensions) {
                    (Some(extension), true) => format!("{extension}:{base}"),
                    _ => base.clone(),
                };
                let enabled = !disabled.iter().any(|one| self.same(one, &name) || (group.is_some() && self.same(one, &base)));
                let entry = common::listed(&name, front.description.as_deref(), Some(&found.file), kind, group.as_deref(), enabled);
                match list.iter_mut().find(|(known, _)| self.same(known, &name)) {
                    Some(slot) => slot.1 = entry,
                    None => list.push((name, entry)),
                }
            }
        }
        Ok(json!({ "skills": list.into_iter().map(|(_, entry)| entry).collect::<Vec<_>>(), "errors": [] }))
    }

    /// Makes new sessions load the Agent's skills (`agent` null: every skill): puts `names` in
    /// `skills.disabled`, takes out what Lodestar put there before, and notes it in `<id>.json`.
    pub fn apply(&self, data_dir: &Path, agent: Option<String>, names: Vec<String>) -> Result<Value, String> {
        let home = self.home().ok_or("no home folder")?;
        let path = home.join(SETTINGS);
        let record = data_dir.join(format!("{}.json", self.id));
        let previous = common::read_record(&record);
        let unreadable = format!("{SETTINGS} can't be read, so it was left alone");
        let (added, backup) = common::save_settings(&path, &home.join(BACKUP), &|text| {
            let root = jsonc::parse(text).map_err(|error| format!("{unreadable} ({error})"))?;
            let node = root.as_ref().and_then(|root| jsonc::find(root, &PATH));
            let current = match node {
                None => vec![],
                Some(node) => jsonc::strings(node).ok_or("`skills.disabled` in settings.json isn't a list of names; it was left alone")?,
            };
            // A list written on one line stays on one line.
            let is_inline = node.is_some_and(|node| !text[node.start..node.end].contains('\n'));
            let kept: Vec<String> = current.iter().filter(|one| !previous.iter().any(|old| old == *one)).cloned().collect();
            let added = common::to_add(&names, &kept, &|a, b| self.same(a, b));
            let wanted: Vec<String> = kept.iter().chain(&added).cloned().collect();
            let edited = if wanted == current {
                text.to_string()
            } else if wanted.is_empty() {
                jsonc::remove(text, &PATH)?
            } else if is_inline {
                jsonc::set(text, &PATH, &jsonc::inline_list(&wanted))?
            } else {
                jsonc::set(text, &PATH, &jsonc::string_list(&wanted))?
            };
            check(text, &edited, &wanted)?;
            Ok((edited, added))
        })?;
        common::write_record(&record, &agent, &names, &added, &path)?;
        Ok(common::applied(names.len(), previous.len(), &path, backup))
    }
}

/// Reads an edit back: every setting but `skills.disabled` as before, and the list as meant.
fn check(before: &str, after: &str, wanted: &[String]) -> Result<(), String> {
    let old = jsonc::value(before).map_err(|_| "settings.json can't be read, so it was left alone".to_string())?;
    let new = jsonc::value(after).map_err(|_| "the edited settings.json would not read back; it was left alone".to_string())?;
    if jsonc::without(&old, &PATH) != jsonc::without(&new, &PATH) {
        return Err("the edit would have changed other settings than the skill switches; settings.json was left alone".into());
    }
    let list: Vec<String> = new["skills"]["disabled"].as_array().map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    if list != wanted {
        return Err("the edited settings.json would not switch off the skills it should; it was left alone".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_keeps_the_persons_names_and_comments() {
        let text = "{\n  // mine\n  \"skills\": { \"disabled\": [\"Mine\"] },\n  \"ui\": { \"theme\": \"x\" }\n}\n";
        let wanted = vec!["Mine".to_string(), "beta".to_string()];
        let edited = jsonc::set(text, &PATH, &jsonc::string_list(&wanted)).unwrap();
        check(text, &edited, &wanted).unwrap();
        assert!(edited.contains("// mine"));
        assert!(check(text, &edited.replace("\"x\"", "\"y\""), &wanted).is_err());
    }
}
