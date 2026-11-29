//! The agent platforms whose skills Lodestar switches besides Claude Code, by the ids the page uses.
//! Each answers the same four things: where it is, which skills it has, switching the skills an
//! Agent leaves out off for its new sessions, and the folder its settings are in.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::{codex, gemini, hermes, openclaw, opencode};

/// The platforms, as the page names them. Each has two files in the data folder: `<id>.json`, what
/// Lodestar set for it, and `<id>-skills.json`, its skills as last read.
pub const IDS: [&str; 6] = ["codex", "hermes", "gemini", "qwen", "opencode", "openclaw"];

/// Where the platform is and where its settings are; None where it isn't installed.
pub fn info(id: &str) -> Option<Value> {
    match id {
        "codex" => codex::info(),
        "hermes" => hermes::info(),
        "gemini" => gemini::GEMINI.info(),
        "qwen" => gemini::QWEN.info(),
        "opencode" => opencode::info(),
        "openclaw" => openclaw::info(),
        _ => None,
    }
}

/// Every skill the platform has, as it lists them.
pub fn skills(id: &str) -> Result<Value, String> {
    match id {
        "codex" => codex::skills(),
        "hermes" => hermes::skills(),
        "gemini" => gemini::GEMINI.skills(),
        "qwen" => gemini::QWEN.skills(),
        "opencode" => opencode::skills(),
        "openclaw" => openclaw::skills(),
        _ => Err(format!("no platform called {id}")),
    }
}

/// Switches `names` off for the platform's new sessions, for the Agent `agent` (null: every skill).
pub fn apply(id: &str, data_dir: &Path, agent: Option<String>, names: Vec<String>) -> Result<Value, String> {
    match id {
        "codex" => codex::apply(data_dir, agent, names),
        "hermes" => hermes::apply(data_dir, agent, names),
        "gemini" => gemini::GEMINI.apply(data_dir, agent, names),
        "qwen" => gemini::QWEN.apply(data_dir, agent, names),
        "opencode" => opencode::apply(data_dir, agent, names),
        "openclaw" => openclaw::apply(data_dir, agent, names),
        _ => Err(format!("no platform called {id}")),
    }
}

#[cfg(test)]
mod e2e {
    use super::*;

    /// Drives a real platform, to check the result with the platform's own tools:
    /// `LODESTAR_E2E=<id> [LODESTAR_E2E_OFF=a,b LODESTAR_E2E_DATA=<folder>] cargo test e2e -- --ignored --nocapture`.
    /// With LODESTAR_E2E_OFF set (empty for every skill), the skills named are switched off first.
    #[test]
    #[ignore]
    fn e2e() {
        let id = std::env::var("LODESTAR_E2E").expect("LODESTAR_E2E");
        println!("INFO {}", info(&id).map_or("null".into(), |value| value.to_string()));
        if let Ok(off) = std::env::var("LODESTAR_E2E_OFF") {
            let names: Vec<String> = off.split(',').map(str::trim).filter(|name| !name.is_empty()).map(String::from).collect();
            let data = PathBuf::from(std::env::var("LODESTAR_E2E_DATA").expect("LODESTAR_E2E_DATA"));
            let agent = (!names.is_empty()).then(|| "E2E".to_string());
            match apply(&id, &data, agent, names) {
                Ok(done) => println!("APPLY {done}"),
                Err(error) => println!("APPLY-ERROR {error}"),
            }
        }
        match skills(&id) {
            Ok(list) => println!("SKILLS {list}"),
            Err(error) => println!("SKILLS-ERROR {error}"),
        }
    }
}

/// The folder the platform's settings are in.
pub fn folder(id: &str) -> Option<PathBuf> {
    match id {
        "codex" => codex::home(),
        "hermes" => hermes::home(),
        "gemini" => gemini::GEMINI.home(),
        "qwen" => gemini::QWEN.home(),
        "opencode" => opencode::config_dir(),
        "openclaw" => openclaw::state_dir(),
        _ => None,
    }
}
