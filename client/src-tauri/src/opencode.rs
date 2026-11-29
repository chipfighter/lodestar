//! OpenCode: the skills it has, asked of OpenCode itself, and hiding skills from new OpenCode
//! sessions by the Agent the person picks in Lodestar.
//!
//! OpenCode hides a skill from the model where `permission.skill` maps its name to "deny", the
//! last matching rule winning. It reads `config.json`, `opencode.json` and `opencode.jsonc` from
//! its config folder, in that order, and merges them, a later file's keys coming after an earlier
//! one's. So Lodestar writes its rules at the end of `permission.skill` in the last of those files
//! there is, where they come after the person's own rules, and takes out only the rules it wrote.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{json, Value};

use crate::{
    common::{self, Launcher},
    jsonc,
};

const RECORD: &str = "opencode.json";
const FILES: [&str; 3] = ["config.json", "opencode.json", "opencode.jsonc"];
const PATH: [&str; 2] = ["permission", "skill"];

/// OpenCode's config folder: `opencode` in XDG_CONFIG_HOME, else `~/.config/opencode`, on Windows too.
pub fn config_dir() -> Option<PathBuf> {
    common::env_value("XDG_CONFIG_HOME").map(PathBuf::from).or_else(|| common::user_home().map(|home| home.join(".config"))).map(|base| base.join("opencode"))
}

/// The file Lodestar writes: the last of OpenCode's global config files there is, else a new opencode.jsonc.
fn target(dir: &Path) -> PathBuf {
    FILES.iter().rev().map(|name| dir.join(name)).find(|path| path.is_file()).unwrap_or_else(|| dir.join("opencode.jsonc"))
}

/// OpenCode's program: LODESTAR_OPENCODE names one; else the one on PATH (an npm install's own
/// program rather than its shim), else the install script's `~/.opencode/bin`.
fn find() -> Option<Launcher> {
    if let Some(own) = common::env_value("LODESTAR_OPENCODE") {
        return Some(Launcher::direct(PathBuf::from(own)));
    }
    let script = common::user_home().map(|home| home.join(".opencode").join("bin")).into_iter().collect::<Vec<_>>();
    common::on_path("opencode", &script, &|dir| {
        let exe = dir.join("node_modules").join("opencode-ai").join("bin").join(if cfg!(windows) { "opencode.exe" } else { "opencode" });
        exe.is_file().then(|| Launcher::direct(exe))
    })
}

pub fn info() -> Option<Value> {
    let launcher = find()?;
    let dir = config_dir()?;
    Some(json!({
        "program": launcher.shown(),
        "home": dir.to_string_lossy(),
        "config": target(&dir).to_string_lossy(),
    }))
}

/// `*` stands for any run of characters and `?` for one, as in OpenCode's rules.
fn wildcard(pattern: &str, name: &str) -> bool {
    fn walk(pattern: &[char], name: &[char]) -> bool {
        match pattern.split_first() {
            None => name.is_empty(),
            Some(('*', rest)) => (0..=name.len()).any(|skip| walk(rest, &name[skip..])),
            Some(('?', rest)) => !name.is_empty() && walk(rest, &name[1..]),
            Some((c, rest)) => name.first() == Some(c) && walk(rest, &name[1..]),
        }
    }
    walk(&pattern.chars().collect::<Vec<_>>(), &name.chars().collect::<Vec<_>>())
}

/// The skill rules of a config file, in order: `permission.skill`'s patterns, or one rule for every
/// skill where `permission` or `permission.skill` is a single word.
fn rules(text: &str) -> Vec<(String, String)> {
    let Ok(value) = jsonc::value(text) else { return vec![] };
    match (&value["permission"], &value["permission"]["skill"]) {
        (Value::String(all), _) | (_, Value::String(all)) => vec![("*".into(), all.clone())],
        (_, Value::Object(map)) => {
            // The value's own order is lost to the map, so the order comes from the text.
            let root = jsonc::parse(text).ok().flatten();
            let skill = root.as_ref().and_then(|root| jsonc::find(root, &PATH));
            skill.map(|node| jsonc::members(node).iter().filter_map(|one| map.get(&one.key).and_then(Value::as_str).map(|action| (one.key.clone(), action.to_string()))).collect()).unwrap_or_default()
        }
        _ => vec![],
    }
}

/// Every skill OpenCode lists to its sessions, as `opencode debug skill` gives them.
pub fn skills() -> Result<Value, String> {
    let launcher = find().ok_or("OpenCode was not found")?;
    let dir = config_dir().ok_or("no home folder")?;
    let cwd = if dir.is_dir() { Some(dir.clone()) } else { common::user_home() };
    let out = common::run(&launcher, &["debug", "skill"], cwd.as_deref(), Duration::from_secs(60))?;
    let listed = common::json_in(&out, '[')?;
    // Every global file's rules, in the order OpenCode merges them.
    let rules: Vec<(String, String)> = FILES.iter().flat_map(|name| rules(&fs::read_to_string(dir.join(name)).unwrap_or_default())).collect();
    let mut list = Vec::new();
    for item in listed.as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(name) = item["name"].as_str().filter(|name| !name.is_empty()) else { continue };
        let location = item["location"].as_str().unwrap_or_default();
        let is_builtin = location.starts_with('<');
        let decision = rules.iter().rev().find(|(pattern, _)| wildcard(pattern, name)).map(|(_, action)| action.as_str());
        let path = (!is_builtin && !location.is_empty()).then(|| PathBuf::from(location));
        list.push(common::listed(name, item["description"].as_str(), path.as_deref(), if is_builtin { "builtin" } else { "own" }, None, decision != Some("deny")));
    }
    Ok(json!({ "skills": list, "errors": [] }))
}

/// Hides `names` from new OpenCode sessions (the Agent `agent`; null for every skill): takes out
/// the rules Lodestar wrote before and puts a "deny" rule for each name at the end of
/// `permission.skill`, but for names the person has a rule of their own for.
pub fn apply(data_dir: &Path, agent: Option<String>, names: Vec<String>) -> Result<Value, String> {
    let dir = config_dir().ok_or("no home folder")?;
    let path = target(&dir);
    let file = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let record = data_dir.join(RECORD);
    let previous = common::read_record(&record);
    let deny = jsonc::literal("\"deny\"");
    let (added, backup) = common::save_settings(&path, &dir.join(format!("{file}.lodestar-backup")), &|text| {
        let root = jsonc::parse(text).map_err(|error| format!("OpenCode's {file} can't be read, so it was left alone ({error})"))?;
        if let Some(root) = &root {
            for depth in 1..=PATH.len() {
                if jsonc::find(root, &PATH[..depth]).is_some_and(|node| !matches!(node.kind, jsonc::Kind::Object(_))) {
                    return Err(format!("OpenCode's {file} sets `{}` to one value for every skill; Lodestar left it alone", PATH[..depth].join(".")));
                }
            }
        }
        // Lodestar's old rules go: those it wrote that still say "deny".
        let mut edited = text.to_string();
        for name in &previous {
            let is_ours = jsonc::parse(&edited)?.as_ref().and_then(|root| jsonc::find(root, &[PATH[0], PATH[1], name.as_str()])).is_some_and(|node| node.kind == jsonc::Kind::Str("deny".into()));
            if is_ours {
                edited = jsonc::remove(&edited, &[PATH[0], PATH[1], name.as_str()])?;
            }
        }
        let own: Vec<String> = jsonc::parse(&edited)?.as_ref().and_then(|root| jsonc::find(root, &PATH)).map(|node| jsonc::members(node).iter().map(|one| one.key.clone()).collect()).unwrap_or_default();
        let added = common::to_add(&names, &own, &|a, b| a == b);
        let pairs: Vec<(String, jsonc::Render)> = added.iter().map(|name| (name.clone(), &deny as jsonc::Render)).collect();
        let edited = jsonc::append(&edited, &PATH, &pairs)?;
        check(text, &edited, &previous, &added, &file)?;
        Ok((edited, added))
    })?;
    common::write_record(&record, &agent, &names, &added, &path)?;
    Ok(common::applied(names.len(), previous.len(), &path, backup))
}

/// Reads an edit back: every setting as before but Lodestar's rules, each new rule a "deny", and
/// all of them after the person's own rules.
fn check(before: &str, after: &str, previous: &[String], added: &[String], file: &str) -> Result<(), String> {
    let old = jsonc::value(before).map_err(|_| format!("OpenCode's {file} can't be read, so it was left alone"))?;
    let new = jsonc::value(after).map_err(|_| format!("the edited {file} would not read back; it was left alone"))?;
    let mut old_rest = old.clone();
    for name in previous {
        if old["permission"]["skill"][name.as_str()] == "deny" {
            old_rest = jsonc::without(&old_rest, &[PATH[0], PATH[1], name.as_str()]);
        }
    }
    let mut new_rest = new.clone();
    for name in added {
        if new["permission"]["skill"][name.as_str()] != "deny" {
            return Err(format!("the edited {file} would not hide the skills it should; it was left alone"));
        }
        new_rest = jsonc::without(&new_rest, &[PATH[0], PATH[1], name.as_str()]);
    }
    // `permission.skill` and `permission` left empty count as not there, on both sides.
    let prune = |value: &Value| jsonc::without(value, &[PATH[0], PATH[1], "\u{0}"]);
    if prune(&old_rest) != prune(&new_rest) {
        return Err(format!("the edit would have changed OpenCode settings other than its skill rules; {file} was left alone"));
    }
    let root = jsonc::parse(after)?.ok_or("the edited file is empty")?;
    let keys: Vec<&str> = skill_rules(&root).iter().map(|one| one.key.as_str()).collect();
    let first_ours = keys.iter().position(|key| added.iter().any(|name| name == key));
    if first_ours.is_some_and(|at| keys[at..].iter().any(|key| !added.iter().any(|name| name == key))) {
        return Err(format!("Lodestar's rules would not come last in {file}; it was left alone"));
    }
    Ok(())
}

fn skill_rules(root: &jsonc::Node) -> &[jsonc::Member] {
    jsonc::find(root, &PATH).map(jsonc::members).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wildcards_match_as_in_opencode() {
        assert!(wildcard("*", "anything"));
        assert!(wildcard("internal-*", "internal-x"));
        assert!(!wildcard("internal-*", "x-internal"));
        assert!(wildcard("a?c", "abc"));
        assert!(!wildcard("a?c", "ac"));
    }

    #[test]
    fn the_last_matching_rule_decides() {
        let text = "{\n  // mine\n  \"permission\": { \"skill\": { \"*\": \"allow\", \"internal-*\": \"deny\", \"internal-ok\": \"allow\" } }\n}";
        let found = rules(text);
        let decide = |name: &str| found.iter().rev().find(|(pattern, _)| wildcard(pattern, name)).map(|(_, action)| action.clone());
        assert_eq!(decide("internal-x").as_deref(), Some("deny"));
        assert_eq!(decide("internal-ok").as_deref(), Some("allow"));
        assert_eq!(decide("other").as_deref(), Some("allow"));
        assert_eq!(rules("{ \"permission\": \"ask\" }"), vec![("*".to_string(), "ask".to_string())]);
    }

    #[test]
    fn a_check_wants_lodestars_rules_last_and_nothing_else_changed() {
        let before = "{\n  \"permission\": {\n    \"skill\": {\n      \"*\": \"allow\"\n    }\n  }\n}\n";
        let after = "{\n  \"permission\": {\n    \"skill\": {\n      \"*\": \"allow\",\n      \"beta\": \"deny\"\n    }\n  }\n}\n";
        check(before, after, &[], &["beta".into()], "opencode.json").unwrap();
        let first = "{\n  \"permission\": {\n    \"skill\": {\n      \"beta\": \"deny\",\n      \"*\": \"allow\"\n    }\n  }\n}\n";
        assert!(check(before, first, &[], &["beta".into()], "opencode.json").is_err());
        assert!(check(before, &after.replace("allow", "ask"), &[], &["beta".into()], "opencode.json").is_err());
    }
}
