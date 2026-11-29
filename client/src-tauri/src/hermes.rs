//! Hermes Agent: the skills it has, and switching skills off for new Hermes sessions by the Agent
//! the person picks in Lodestar.
//!
//! Hermes keeps its skills in the skills folder of its home (most in category folders, as
//! `<category>/<skill>/SKILL.md`) and in the folders its config.yaml lists as `skills.external_dirs`.
//! It leaves out of every session the names `skills.disabled` holds. Lodestar adds to that list the
//! skills the Agent leaves out, and takes out only the names it added itself.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use serde_json::{json, Value};

use crate::{
    common::{self, Launcher},
    yamlcfg,
};

const RECORD: &str = "hermes.json";
const BACKUP: &str = "config.yaml.lodestar-backup";

/// Folders Hermes doesn't look in for skills.
const SKIPPED: [&str; 14] = [
    ".git", ".github", ".hub", ".archive", ".venv", "venv", "node_modules", "site-packages", "__pycache__", ".tox", ".nox",
    ".pytest_cache", ".mypy_cache", ".ruff_cache",
];

/// Hermes's home, by its own rule: HERMES_HOME, else `%LOCALAPPDATA%\hermes` on Windows and `~/.hermes` elsewhere.
pub fn home() -> Option<PathBuf> {
    if let Some(own) = common::env_value("HERMES_HOME") {
        return common::expand_home(&own);
    }
    if cfg!(windows) {
        if let Some(local) = common::env_value("LOCALAPPDATA") {
            return Some(PathBuf::from(local).join("hermes"));
        }
    }
    common::user_home().map(|home| home.join(".hermes"))
}

fn config(home: &Path) -> PathBuf {
    home.join("config.yaml")
}

/// Hermes's program, to show where it is: LODESTAR_HERMES names one, else the one on PATH.
fn find() -> Option<Launcher> {
    if let Some(own) = common::env_value("LODESTAR_HERMES") {
        return Some(Launcher::direct(PathBuf::from(own)));
    }
    common::on_path("hermes", &[], &|_| None)
}

/// Where Hermes is and where its settings are; null where it isn't set up here.
pub fn info() -> Option<Value> {
    let home = home()?;
    if !config(&home).is_file() && !home.join("skills").is_dir() {
        return None;
    }
    Some(json!({
        "program": find().map(|launcher| launcher.shown()),
        "home": home.to_string_lossy(),
        "config": config(&home).to_string_lossy(),
    }))
}

/// Every skill Hermes has: those of its skills folder, then those of `skills.external_dirs`
/// (a name already found keeps its first skill, as in Hermes). A skill in a category folder is in
/// that category's group; one at the top of a folder is installed on its own.
pub fn skills() -> Result<Value, String> {
    let home = home().ok_or("no home folder")?;
    let text = fs::read_to_string(config(&home)).unwrap_or_default();
    let doc = yamlcfg::load(&text).unwrap_or(yaml_rust2::Yaml::Null);
    let disabled = yamlcfg::skills_list(&doc, "disabled");
    let mut roots = vec![home.join("skills")];
    roots.extend(yamlcfg::skills_list(&doc, "external_dirs").iter().filter_map(|dir| common::expand_home(dir)));

    let mut seen = BTreeSet::new();
    let mut list = Vec::new();
    for root in roots {
        for found in common::find_skills(&root, 8, &|name| SKIPPED.contains(&name)) {
            let folder = found.dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            let front = common::frontmatter(&found.file);
            if front.as_ref().is_some_and(|front| !common::runs_here(&front.strings("platforms"))) {
                continue;
            }
            let name = front.as_ref().and_then(|front| front.name.clone()).unwrap_or_else(|| folder.clone());
            if !seen.insert(name.clone()) {
                continue;
            }
            let group = (found.parts.len() >= 2).then(|| found.parts[..found.parts.len() - 1].join("/"));
            let enabled = !disabled.iter().any(|one| *one == name || *one == folder);
            let description = front.as_ref().and_then(|front| front.description.as_deref());
            let kind = if group.is_some() { "group" } else { "own" };
            list.push(common::listed(&name, description, Some(&found.file), kind, group.as_deref(), enabled));
        }
    }
    Ok(json!({ "skills": list, "errors": [] }))
}

/// Makes new Hermes sessions load the Agent's skills (`agent` null: every skill): puts `names` in
/// `skills.disabled`, takes out what Lodestar put there before, and notes it in hermes.json.
pub fn apply(data_dir: &Path, agent: Option<String>, names: Vec<String>) -> Result<Value, String> {
    let home = home().ok_or("no home folder")?;
    let path = config(&home);
    let record = data_dir.join(RECORD);
    let previous = common::read_record(&record);
    let (added, backup) = common::save_settings(&path, &home.join(BACKUP), &|text| {
        let doc = yamlcfg::load(text).map_err(|_| "Hermes's config.yaml can't be read, so it was left alone".to_string())?;
        // The person's own names stay; Lodestar's old ones go.
        let kept: Vec<String> = yamlcfg::skills_list(&doc, "disabled").into_iter().filter(|one| !previous.contains(one)).collect();
        let added = common::to_add(&names, &kept, &|a, b| a == b);
        let wanted: Vec<String> = kept.iter().chain(&added).cloned().collect();
        let edited = yamlcfg::set_disabled(text, &wanted)?;
        yamlcfg::check(text, &edited, &wanted)?;
        Ok((edited, added))
    })?;
    common::write_record(&record, &agent, &names, &added, &path)?;
    Ok(common::applied(names.len(), previous.len(), &path, backup))
}
