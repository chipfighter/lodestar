//! Editing Hermes Agent's config.yaml: only the `disabled` list under `skills`, line by line, so
//! that the person's comments and layout stay. Every edit is read back with a YAML reader: if any
//! other setting would change, or the list wouldn't come out as meant, nothing is written.

use yaml_rust2::{Yaml, YamlLoader};

use crate::common::scalar_text;

/// The file's first document; an empty file is an empty mapping.
pub fn load(text: &str) -> Result<Yaml, String> {
    let docs = YamlLoader::load_from_str(text).map_err(|error| error.to_string())?;
    Ok(docs.into_iter().next().unwrap_or(Yaml::Hash(Default::default())))
}

/// A list of strings (or one string) under `skills.<key>`.
pub fn skills_list(doc: &Yaml, key: &str) -> Vec<String> {
    match &doc["skills"][key] {
        Yaml::Array(items) => items.iter().filter_map(scalar_text).collect(),
        other => scalar_text(other).into_iter().collect(),
    }
}

fn indent_of(line: &str) -> usize {
    line.chars().take_while(|c| *c == ' ').count()
}

fn bare(line: &str) -> &str {
    line.trim_end_matches(['\r', '\n'])
}

/// Blank, or only a comment.
fn is_quiet(line: &str) -> bool {
    let content = bare(line).trim();
    content.is_empty() || content.starts_with('#')
}

/// What follows `key:` on a line that holds that key at `indent`; None where the line holds another.
fn after_key<'a>(line: &'a str, indent: usize, key: &str) -> Option<&'a str> {
    let line = bare(line);
    if indent_of(line) != indent {
        return None;
    }
    let rest = line[indent..].strip_prefix(key)?.trim_start_matches([' ', '\t']);
    let rest = rest.strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then(|| rest.trim())
}

/// A value with nothing in it, written on the key's line.
fn is_empty_value(rest: &str) -> bool {
    let value = rest.split(" #").next().unwrap_or("").trim();
    value.is_empty() || matches!(value, "{}" | "null" | "~" | "Null" | "NULL")
}

/// A name as YAML reads it back unchanged: plain where that's safe, else in double quotes.
fn scalar(name: &str) -> String {
    let is_plain = name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
        && !matches!(name.to_ascii_lowercase().as_str(), "true" | "false" | "yes" | "no" | "on" | "off" | "null" | "y" | "n");
    if is_plain {
        name.to_string()
    } else {
        serde_json::to_string(name).unwrap_or_else(|_| "\"\"".into())
    }
}

/// The name on a one-line list item (`- name  # note`); None where the line isn't one.
fn item_name(line: &str) -> Option<String> {
    let value = bare(line).trim_start().strip_prefix("- ")?.trim_start();
    if value.starts_with('"') {
        let mut escaped = false;
        let close = value.char_indices().skip(1).find(|(_, c)| {
            let is_end = *c == '"' && !escaped;
            escaped = *c == '\\' && !escaped;
            is_end
        })?;
        return serde_json::from_str(&value[..=close.0]).ok();
    }
    if let Some(inner) = value.strip_prefix('\'') {
        let close = inner.match_indices('\'').map(|(at, _)| at).find(|at| !inner[at + 1..].starts_with('\'') && (*at == 0 || !inner[..*at].ends_with('\'')))?;
        return Some(inner[..close].replace("''", "'"));
    }
    let plain = value.split(" #").next().unwrap_or("").trim_end();
    (!plain.is_empty() && !plain.starts_with(['[', '{', '&', '*', '!', '|', '>'])).then(|| plain.to_string())
}

/// config.yaml's text with `skills.disabled` holding `names`, or without it where `names` is empty.
/// Everything else stays as it was, byte for byte.
pub fn set_disabled(text: &str, names: &[String]) -> Result<String, String> {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut lines: Vec<String> = text.split_inclusive('\n').map(str::to_string).collect();
    let unit = lines.iter().filter(|line| !is_quiet(line)).map(|line| indent_of(line)).find(|indent| *indent > 0).unwrap_or(2);
    let item = |indent: usize, name: &str| format!("{}- {}{nl}", " ".repeat(indent), scalar(name));

    let Some(head) = lines.iter().position(|line| after_key(line, 0, "skills").is_some()) else {
        if names.is_empty() {
            return Ok(text.to_string());
        }
        // No `skills` yet: it goes at the end.
        let mut out = text.to_string();
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        out.push_str(&format!("skills:{nl}{}disabled:{nl}", " ".repeat(unit)));
        for name in names {
            out.push_str(&item(unit, name));
        }
        return Ok(out);
    };
    let head_rest = after_key(&lines[head], 0, "skills").unwrap_or("").to_string();
    let is_block = head_rest.is_empty() || head_rest.starts_with('#');
    if !is_block && !is_empty_value(&head_rest) {
        return Err("config.yaml writes `skills` on one line; Lodestar left it alone".into());
    }

    // The block under `skills:`: up to the next line at the left edge.
    let end = (head + 1..lines.len()).find(|at| !is_quiet(&lines[*at]) && indent_of(&lines[*at]) == 0).unwrap_or(lines.len());
    let child = (head + 1..end).find(|at| !is_quiet(&lines[*at])).map(|at| indent_of(&lines[at]));
    let indent = child.unwrap_or(unit);
    let entry = if is_block { (head + 1..end).find(|at| after_key(&lines[*at], indent, "disabled").is_some()) } else { None };

    let Some(at) = entry else {
        if names.is_empty() {
            return Ok(text.to_string());
        }
        // No list yet: it goes first under `skills:`.
        let mut block = format!("{}disabled:{nl}", " ".repeat(indent));
        for name in names {
            block.push_str(&item(indent, name));
        }
        if !is_block {
            lines[head] = format!("skills:{nl}");
        } else if !lines[head].ends_with('\n') {
            lines[head].push_str(nl);
        }
        lines.insert(head + 1, block);
        return Ok(lines.concat());
    };

    // The list's own lines: its key's, and below it the items (deeper, or `- ` at the key's indent).
    let rest = after_key(&lines[at], indent, "disabled").unwrap_or("").to_string();
    let mut last = at;
    let mut item_indent = None;
    if rest.is_empty() || rest.starts_with('#') {
        for next in at + 1..end {
            let line = bare(&lines[next]);
            if is_quiet(line) {
                continue;
            }
            let deeper = indent_of(line) > indent;
            let dash = indent_of(line) == indent && (line[indent..].starts_with("- ") || &line[indent..] == "-");
            if !deeper && !dash {
                break;
            }
            if item_indent.is_none() && line.trim_start().starts_with('-') {
                item_indent = Some(indent_of(line));
            }
            last = next;
        }
    } else if rest.starts_with('[') && !rest.contains(']') {
        return Err("config.yaml's `skills.disabled` list spans several lines; Lodestar left it alone".into());
    }

    let mut replacement = String::new();
    if !names.is_empty() {
        // A list written one item a line keeps the lines of the names that stay, comments and all;
        // the names that go lose theirs, and new names come at the end.
        let mut kept: Option<(String, Vec<String>)> = (item_indent.is_some() && (rest.is_empty() || rest.starts_with('#'))).then(|| (String::new(), Vec::new()));
        for line in &lines[at + 1..=last] {
            let Some((body, done)) = kept.as_mut() else { break };
            let ended = if line.ends_with('\n') { line.clone() } else { format!("{line}{nl}") };
            if is_quiet(line) {
                body.push_str(&ended);
                continue;
            }
            match item_name(line) {
                Some(name) if names.contains(&name) && !done.contains(&name) => {
                    body.push_str(&ended);
                    done.push(name);
                }
                Some(_) => {}
                // An item over several lines: the list is written afresh.
                None => kept = None,
            }
        }
        match kept {
            Some((body, done)) => {
                let key = &lines[at];
                replacement.push_str(if key.ends_with('\n') { key } else { "" });
                if !key.ends_with('\n') {
                    replacement.push_str(&format!("{key}{nl}"));
                }
                replacement.push_str(&body);
                for name in names.iter().filter(|name| !done.contains(name)) {
                    replacement.push_str(&item(item_indent.unwrap_or(indent), name));
                }
            }
            None => {
                replacement.push_str(&format!("{}disabled:{nl}", " ".repeat(indent)));
                for name in names {
                    replacement.push_str(&item(item_indent.unwrap_or(indent), name));
                }
            }
        }
    }
    let had_newline = lines[last].ends_with('\n');
    lines.splice(at..=last, [replacement]);
    if !had_newline && !names.is_empty() {
        let tail = lines[at].trim_end_matches(['\r', '\n']).len();
        lines[at].truncate(tail);
    }
    if names.is_empty() {
        // `skills:` with nothing left under it goes too: an empty `skills` reads as null, not as no settings.
        // The list's lines became one (empty) line, so the block ends that much sooner.
        let end = end - (last - at);
        let is_left = (head + 1..end).any(|at| !is_quiet(&lines[at]));
        if !is_left {
            lines.remove(head);
        }
    }
    Ok(lines.concat())
}

/// A document with Lodestar's part taken out: the `disabled` list, and `skills` where nothing else is in it.
fn without_list(doc: &Yaml) -> Yaml {
    let mut doc = doc.clone();
    if let Yaml::Hash(top) = &mut doc {
        let key = Yaml::String("skills".into());
        let is_empty = match top.get_mut(&key) {
            Some(Yaml::Hash(skills)) => {
                skills.remove(&Yaml::String("disabled".into()));
                skills.is_empty()
            }
            Some(Yaml::Null) => true,
            _ => false,
        };
        if is_empty {
            top.remove(&key);
        }
    }
    doc
}

/// Reads an edit back: every setting but `skills.disabled` as before, and the list as meant.
pub fn check(before: &str, after: &str, names: &[String]) -> Result<(), String> {
    let old = load(before).map_err(|_| "config.yaml can't be read, so it was left alone".to_string())?;
    let new = load(after).map_err(|_| "the edited config.yaml would not read back; it was left alone".to_string())?;
    if without_list(&old) != without_list(&new) {
        return Err("the edit would have changed Hermes settings other than its skill switches; config.yaml was left alone".into());
    }
    // The list is a set: its order doesn't matter to Hermes.
    let mut got = skills_list(&new, "disabled");
    let mut meant = names.to_vec();
    got.sort();
    meant.sort();
    if got != meant {
        return Err("the edited config.yaml would not switch off the skills it should; it was left alone".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|one| one.to_string()).collect()
    }

    const CONFIG: &str = "# Hermes settings\nmodel:\n  default: some-model   # trailing note\nskills:\n  creation_nudge_interval: 15\nagent:\n  max_turns: 60\n";

    #[test]
    fn the_list_goes_first_under_skills_and_comes_out_again() {
        let names = list(&["beta", "gamma"]);
        let edited = set_disabled(CONFIG, &names).unwrap();
        assert_eq!(
            edited,
            "# Hermes settings\nmodel:\n  default: some-model   # trailing note\nskills:\n  disabled:\n  - beta\n  - gamma\n  creation_nudge_interval: 15\nagent:\n  max_turns: 60\n"
        );
        check(CONFIG, &edited, &names).unwrap();
        let back = set_disabled(&edited, &[]).unwrap();
        assert_eq!(back, CONFIG);
    }

    #[test]
    fn a_list_hermes_wrote_is_replaced_where_it_is() {
        let text = "skills:\n  creation_nudge_interval: 15\n  disabled:\n  - old\n  - other\n  external_dirs: []\nagent: {}\n";
        let edited = set_disabled(text, &list(&["old", "new"])).unwrap();
        assert_eq!(edited, "skills:\n  creation_nudge_interval: 15\n  disabled:\n  - old\n  - new\n  external_dirs: []\nagent: {}\n");
        let indented = "skills:\n    disabled:\n        - a\n    x: 1\n";
        assert_eq!(set_disabled(indented, &list(&["b"])).unwrap(), "skills:\n    disabled:\n        - b\n    x: 1\n");
        let flow = "skills:\n  disabled: [a, b]  # mine\n  x: 1\n";
        assert_eq!(set_disabled(flow, &list(&["c"])).unwrap(), "skills:\n  disabled:\n  - c\n  x: 1\n");
    }

    #[test]
    fn skills_is_added_at_the_end_and_taken_away_again() {
        let text = "model:\n    default: x\n";
        let edited = set_disabled(text, &list(&["a"])).unwrap();
        assert_eq!(edited, "model:\n    default: x\nskills:\n    disabled:\n    - a\n");
        check(text, &edited, &list(&["a"])).unwrap();
        assert_eq!(set_disabled(&edited, &[]).unwrap(), text);
        assert_eq!(set_disabled("", &list(&["a"])).unwrap(), "skills:\n  disabled:\n  - a\n");
        assert_eq!(set_disabled("model: x\n", &[]).unwrap(), "model: x\n");
    }

    #[test]
    fn an_empty_skills_value_becomes_a_block() {
        let edited = set_disabled("skills: {}\nx: 1\n", &list(&["a"])).unwrap();
        assert_eq!(edited, "skills:\n  disabled:\n  - a\nx: 1\n");
        check("skills: {}\nx: 1\n", &edited, &list(&["a"])).unwrap();
    }

    #[test]
    fn keeps_crlf_and_quotes_names_yaml_would_misread() {
        let text = "skills:\r\n  x: 1\r\n";
        let names = list(&["yes", "1.0", "a b", "#x", "plain-name_1.2"]);
        let edited = set_disabled(text, &names).unwrap();
        assert!(edited.contains("  - \"yes\"\r\n  - \"1.0\"\r\n  - \"a b\"\r\n  - \"#x\"\r\n  - plain-name_1.2\r\n"), "{edited:?}");
        check(text, &edited, &names).unwrap();
        assert_eq!(set_disabled(&edited, &[]).unwrap(), text);
    }

    #[test]
    fn the_persons_own_lines_and_comments_stay() {
        let text = "skills:\n  disabled:\n  - gamma    # I switched this off myself\n  - 'it''s'\n  - \"q\\\"uote\"\nagent: 1\n";
        let names = list(&["gamma", "it's", "q\"uote", "beta"]);
        let edited = set_disabled(text, &names).unwrap();
        assert_eq!(edited, "skills:\n  disabled:\n  - gamma    # I switched this off myself\n  - 'it''s'\n  - \"q\\\"uote\"\n  - beta\nagent: 1\n");
        check(text, &edited, &names).unwrap();
        let back = set_disabled(&edited, &list(&["gamma", "it's", "q\"uote"])).unwrap();
        assert_eq!(back, text);
        // Lodestar's name before the person's: the order changes nothing.
        let mixed = "skills:\n  disabled:\n  - beta\n  - gamma\n";
        check(mixed, mixed, &list(&["gamma", "beta"])).unwrap();
    }

    #[test]
    fn shapes_it_cant_edit_safely_are_refused() {
        assert!(set_disabled("skills: {disabled: [a]}\n", &list(&["b"])).is_err());
        assert!(set_disabled("skills:\n  disabled: [a,\n    b]\n", &list(&["c"])).is_err());
    }

    #[test]
    fn a_check_catches_a_change_elsewhere() {
        assert!(check(CONFIG, &CONFIG.replace("60", "61"), &[]).is_err());
        assert!(check(CONFIG, CONFIG, &list(&["a"])).is_err());
        assert!(check(CONFIG, CONFIG, &[]).is_ok());
    }
}
