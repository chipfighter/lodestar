//! OpenClaw: the skills it has, asked of OpenClaw itself, and switching skills off by the Agent the
//! person picks in Lodestar.
//!
//! OpenClaw switches a skill off where its openclaw.json (JSON5) has `skills.entries.<name>.enabled`
//! set to false. Lodestar sets that for the skills the Agent leaves out, but in entries where the
//! person set `enabled` themselves, and takes out only what it set. OpenClaw notices the change on
//! its own: running sessions get the new set from their next turn.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use serde_json::{json, Value};

use crate::{
    common::{self, Launcher},
    jsonc,
};

const RECORD: &str = "openclaw.json";
const ENTRIES: [&str; 2] = ["skills", "entries"];

/// OpenClaw's state folder: OPENCLAW_STATE_DIR, else `~/.openclaw`.
pub fn state_dir() -> Option<PathBuf> {
    common::env_value("OPENCLAW_STATE_DIR").and_then(|own| common::expand_home(&own)).or_else(|| common::user_home().map(|home| home.join(".openclaw")))
}

/// Its settings: OPENCLAW_CONFIG_PATH, else openclaw.json in the state folder.
fn config_path() -> Option<PathBuf> {
    common::env_value("OPENCLAW_CONFIG_PATH").and_then(|own| common::expand_home(&own)).or_else(|| state_dir().map(|dir| dir.join("openclaw.json")))
}

/// OpenClaw's program: LODESTAR_OPENCLAW names one (a `.cmd` runs through cmd.exe), else the one on PATH.
fn find() -> Option<Launcher> {
    if let Some(own) = common::env_value("LODESTAR_OPENCLAW") {
        let path = PathBuf::from(own);
        let is_script = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
        return Some(if is_script { Launcher::shim(&path) } else { Launcher::direct(path) });
    }
    common::on_path("openclaw", &[], &|_| None)
}

pub fn info() -> Option<Value> {
    let launcher = find()?;
    Some(json!({
        "program": launcher.shown(),
        "home": state_dir()?.to_string_lossy(),
        "config": config_path()?.to_string_lossy(),
    }))
}

/// Every skill OpenClaw could show its agents, as `openclaw skills list --json` gives them. A skill
/// whose requirements aren't met here (a program or a key it needs) never shows, so it stays out,
/// unless it is switched off.
pub fn skills() -> Result<Value, String> {
    let launcher = find().ok_or("OpenClaw was not found")?;
    let cwd = state_dir().filter(|dir| dir.is_dir()).or_else(common::user_home);
    let out = common::run(&launcher, &["skills", "list", "--json"], cwd.as_deref(), Duration::from_secs(90))?;
    let listed = common::json_in(&out, '{')?;
    let mut list = Vec::new();
    for item in listed["skills"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let Some(name) = item["name"].as_str().filter(|name| !name.is_empty()) else { continue };
        let is_missing = item["missing"].as_object().is_some_and(|missing| missing.values().any(|one| one.as_array().is_some_and(|list| !list.is_empty())));
        let is_off = item["disabled"] == true;
        if is_missing && !is_off {
            continue;
        }
        let is_blocked = item["blockedByAllowlist"] == true || item["blockedByAgentFilter"] == true;
        let source = item["source"].as_str().unwrap_or_default();
        let is_builtin = item["bundled"] == true || source == "openclaw-bundled" || source == "openclaw-custodian";
        list.push(common::listed(name, item["description"].as_str(), None, if is_builtin { "builtin" } else { "own" }, None, !is_off && !is_blocked));
    }
    Ok(json!({ "skills": list, "errors": [] }))
}

fn entry_path(name: &str) -> [&str; 3] {
    [ENTRIES[0], ENTRIES[1], name]
}

fn enabled_path(name: &str) -> [&str; 4] {
    [ENTRIES[0], ENTRIES[1], name, "enabled"]
}

/// Switches `names` off (the Agent `agent`; null for every skill): takes out the switches Lodestar
/// set before, and sets `enabled: false` for each name whose entry doesn't set `enabled` already.
pub fn apply(data_dir: &Path, agent: Option<String>, names: Vec<String>) -> Result<Value, String> {
    let path = config_path().ok_or("no home folder")?;
    let record = data_dir.join(RECORD);
    let previous = common::read_record(&record);
    let off_entry = jsonc::literal("{ \"enabled\": false }");
    let off = jsonc::literal("false");
    let backup = path.with_file_name("openclaw.json.lodestar-backup");
    let (added, backup) = common::save_settings(&path, &backup, &|text| {
        let root = jsonc::parse(text).map_err(|error| format!("OpenClaw's openclaw.json can't be read, so it was left alone ({error})"))?;
        if let Some(root) = &root {
            for depth in 1..=ENTRIES.len() {
                if jsonc::find(root, &ENTRIES[..depth]).is_some_and(|node| !matches!(node.kind, jsonc::Kind::Object(_))) {
                    return Err(format!("openclaw.json has `{}` as something other than an object; Lodestar left it alone", ENTRIES[..depth].join(".")));
                }
            }
        }
        // Lodestar's old switches go: an `enabled: false` it set, and the entry with it where nothing else is left.
        let mut edited = text.to_string();
        for name in &previous {
            let is_ours = jsonc::parse(&edited)?.as_ref().and_then(|root| jsonc::find(root, &enabled_path(name))).is_some_and(|node| node.kind == jsonc::Kind::Bool(false));
            if is_ours {
                edited = jsonc::remove(&edited, &enabled_path(name))?;
            }
        }
        // The names whose entry sets `enabled` already are the person's to decide.
        let root = jsonc::parse(&edited)?;
        let decided: Vec<String> = names
            .iter()
            .filter(|name| root.as_ref().and_then(|root| jsonc::find(root, &enabled_path(name))).is_some())
            .cloned()
            .collect();
        let added = common::to_add(&names, &decided, &|a, b| a == b);
        let mut fresh: Vec<(String, jsonc::Render)> = Vec::new();
        for name in &added {
            let entry = jsonc::parse(&edited)?.as_ref().and_then(|root| jsonc::find(root, &entry_path(name)).map(|node| node.kind.clone()));
            match entry {
                Some(jsonc::Kind::Object(_)) => edited = jsonc::append(&edited, &entry_path(name), &[("enabled".into(), &off)])?,
                Some(_) => return Err(format!("openclaw.json's entry for {name} isn't an object; Lodestar left the file alone")),
                None => fresh.push((name.clone(), &off_entry)),
            }
        }
        let edited = jsonc::append(&edited, &ENTRIES, &fresh)?;
        check(text, &edited, &previous, &added)?;
        Ok((edited, added))
    })?;
    common::write_record(&record, &agent, &names, &added, &path)?;
    Ok(common::applied(names.len(), previous.len(), &path, backup))
}

/// A config without the switches in `names`, and the entries and objects they leave empty.
fn without_switches(value: &Value, names: &[String]) -> Value {
    let mut rest = value.clone();
    for name in names {
        if rest["skills"]["entries"][name.as_str()]["enabled"] == false {
            rest = jsonc::without(&rest, &enabled_path(name));
        }
        rest = jsonc::without(&rest, &[ENTRIES[0], ENTRIES[1], name.as_str(), "\u{0}"]);
    }
    rest
}

/// Reads an edit back: every setting as before but Lodestar's switches, and each new one off.
fn check(before: &str, after: &str, previous: &[String], added: &[String]) -> Result<(), String> {
    let old = jsonc::value(before).map_err(|_| "OpenClaw's openclaw.json can't be read, so it was left alone".to_string())?;
    let new = jsonc::value(after).map_err(|_| "the edited openclaw.json would not read back; it was left alone".to_string())?;
    if added.iter().any(|name| new["skills"]["entries"][name.as_str()]["enabled"] != false) {
        return Err("the edited openclaw.json would not switch off the skills it should; it was left alone".into());
    }
    let every: Vec<String> = previous.iter().chain(added).cloned().collect();
    let old_rest = without_switches(&without_switches(&old, previous), &every);
    let new_rest = without_switches(&without_switches(&new, added), &every);
    if old_rest != new_rest {
        return Err("the edit would have changed OpenClaw settings other than its skill switches; openclaw.json was left alone".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_check_tells_lodestars_switches_from_the_persons() {
        let before = "{\n  // mine\n  skills: {\n    entries: {\n      'image-lab': { apiKey: 'k' },\n      sag: { enabled: false },\n    },\n  },\n}\n";
        let after = "{\n  // mine\n  skills: {\n    entries: {\n      'image-lab': { apiKey: 'k', \"enabled\": false },\n      sag: { enabled: false },\n      \"beta\": { \"enabled\": false },\n    },\n  },\n}\n";
        check(before, after, &[], &["image-lab".into(), "beta".into()]).unwrap();
        // The person's own switch must stay.
        let lost = after.replace("sag: { enabled: false },\n", "");
        assert!(check(before, &lost, &[], &["image-lab".into(), "beta".into()]).is_err());
        // The other fields of an entry must stay.
        assert!(check(before, &after.replace("apiKey: 'k', ", ""), &[], &["image-lab".into(), "beta".into()]).is_err());
    }
}
