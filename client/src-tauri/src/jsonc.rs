//! Editing a JSON settings file that people also edit by hand, comments and all: JSON with comments
//! (Gemini CLI's and Qwen Code's settings.json, OpenCode's opencode.jsonc) and JSON5 (OpenClaw's
//! openclaw.json). The file is read into a tree of byte positions; an edit rewrites only the bytes
//! of what it changes, in the file's own indentation and line endings, and leaves every other byte,
//! comments included, where it was.

use serde_json::Value;

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
    Object(Vec<Member>),
    Array(Vec<Node>),
    Str(String),
    Bool(bool),
    /// A number, `null`, `Infinity` and the like.
    Other,
}

/// A value and where it is in the text: `start` its first byte, `end` the byte after its last.
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub kind: Kind,
    pub start: usize,
    pub end: usize,
}

/// An object's member: its key, where the key starts, its value, and the comma after it, if any.
#[derive(Debug, Clone, PartialEq)]
pub struct Member {
    pub key: String,
    pub start: usize,
    pub value: Node,
    pub comma: Option<usize>,
}

/// Reads the text as JSON5, which takes in plain JSON and JSON with comments. Empty text (or only
/// comments) has no value: None.
pub fn parse(text: &str) -> Result<Option<Node>, String> {
    let mut parser = Parser { s: text.as_bytes(), i: 0 };
    parser.skip()?;
    if parser.i >= parser.s.len() {
        return Ok(None);
    }
    let root = parser.value()?;
    parser.skip()?;
    if parser.i < parser.s.len() {
        return parser.fail("text after the end");
    }
    Ok(Some(root))
}

/// The text's value as JSON, read by the json5 crate: a second reader, to check an edit by.
pub fn value(text: &str) -> Result<Value, String> {
    let bare = text.strip_prefix('\u{feff}').unwrap_or(text);
    if bare.trim().is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    json5::from_str::<Value>(bare).map_err(|error| error.to_string().lines().next().unwrap_or_default().to_string())
}

/// A value without what is at `path`, and without the objects on the way left empty (whether or
/// not something was taken out), so that a file before and after an edit compare by the rest.
pub fn without(value: &Value, path: &[&str]) -> Value {
    fn strip(value: &mut Value, path: &[&str]) {
        let (Some((key, rest)), Value::Object(map)) = (path.split_first(), value) else { return };
        if rest.is_empty() {
            map.remove(*key);
            return;
        }
        if let Some(inner) = map.get_mut(*key) {
            strip(inner, rest);
            if matches!(inner, Value::Object(left) if left.is_empty()) {
                map.remove(*key);
            }
        }
    }
    let mut copy = value.clone();
    strip(&mut copy, path);
    copy
}

struct Parser<'a> {
    s: &'a [u8],
    i: usize,
}

impl Parser<'_> {
    fn fail<T>(&self, what: &str) -> Result<T, String> {
        let line = self.s[..self.i.min(self.s.len())].iter().filter(|&&c| c == b'\n').count() + 1;
        Err(format!("{what} on line {line}"))
    }

    fn at(&self, offset: usize) -> Option<u8> {
        self.s.get(self.i + offset).copied()
    }

    /// Skips blanks and comments.
    fn skip(&mut self) -> Result<(), String> {
        loop {
            let rest = &self.s[self.i.min(self.s.len())..];
            match rest.first() {
                Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c) => self.i += 1,
                // A byte-order mark, a no-break space, the line and paragraph separators.
                Some(0xEF) if rest.starts_with(&[0xEF, 0xBB, 0xBF]) => self.i += 3,
                Some(0xC2) if rest.starts_with(&[0xC2, 0xA0]) => self.i += 2,
                Some(0xE2) if rest.starts_with(&[0xE2, 0x80, 0xA8]) || rest.starts_with(&[0xE2, 0x80, 0xA9]) => self.i += 3,
                Some(b'/') => match rest.get(1) {
                    Some(b'/') => {
                        while self.at(0).is_some_and(|c| c != b'\n') {
                            self.i += 1;
                        }
                    }
                    Some(b'*') => match rest[2..].windows(2).position(|pair| pair == b"*/") {
                        Some(at) => self.i += 2 + at + 2,
                        None => return self.fail("an unclosed comment"),
                    },
                    _ => return self.fail("a stray /"),
                },
                _ => return Ok(()),
            }
        }
    }

    fn value(&mut self) -> Result<Node, String> {
        self.skip()?;
        let start = self.i;
        match self.at(0) {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"' | b'\'') => {
                let text = self.string()?;
                Ok(Node { kind: Kind::Str(text), start, end: self.i })
            }
            Some(_) => {
                let word = self.word()?;
                let kind = match word.as_str() {
                    "true" => Kind::Bool(true),
                    "false" => Kind::Bool(false),
                    _ => Kind::Other,
                };
                Ok(Node { kind, start, end: self.i })
            }
            None => self.fail("a missing value"),
        }
    }

    /// A bare word: a number, true, false, null, or an unquoted key.
    fn word(&mut self) -> Result<String, String> {
        let start = self.i;
        while let Some(c) = self.at(0) {
            let is_part = c.is_ascii_alphanumeric() || matches!(c, b'_' | b'$' | b'.' | b'+' | b'-') || c >= 0x80;
            if !is_part {
                break;
            }
            self.i += 1;
        }
        if self.i == start {
            return self.fail("an unexpected character");
        }
        Ok(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
    }

    fn string(&mut self) -> Result<String, String> {
        let quote = self.s[self.i];
        self.i += 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(c) = self.at(0) else { return self.fail("an unclosed string") };
            self.i += 1;
            if c == quote {
                break;
            }
            if c != b'\\' {
                out.push(c);
                continue;
            }
            let Some(escaped) = self.at(0) else { return self.fail("an unclosed string") };
            self.i += 1;
            match escaped {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'b' => out.push(0x08),
                b'f' => out.push(0x0c),
                b'v' => out.push(0x0b),
                b'0' => out.push(0),
                b'\r' => {
                    if self.at(0) == Some(b'\n') {
                        self.i += 1;
                    }
                }
                b'\n' => {}
                b'x' | b'u' => {
                    let digits = if escaped == b'x' { 2 } else { 4 };
                    let hex = self.s.get(self.i..self.i + digits).and_then(|bytes| std::str::from_utf8(bytes).ok());
                    let Some(code) = hex.and_then(|hex| u32::from_str_radix(hex, 16).ok()) else { return self.fail("a bad escape") };
                    self.i += digits;
                    let mut code = code;
                    // A surrogate pair, written as two escapes.
                    if (0xD800..0xDC00).contains(&code) && self.s.get(self.i..self.i + 2) == Some(b"\\u") {
                        let low = self.s.get(self.i + 2..self.i + 6).and_then(|bytes| std::str::from_utf8(bytes).ok()).and_then(|hex| u32::from_str_radix(hex, 16).ok());
                        if let Some(low) = low.filter(|low| (0xDC00..0xE000).contains(low)) {
                            code = 0x10000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                            self.i += 6;
                        }
                    }
                    let mut buffer = [0u8; 4];
                    out.extend_from_slice(char::from_u32(code).unwrap_or('\u{fffd}').encode_utf8(&mut buffer).as_bytes());
                }
                other => out.push(other),
            }
        }
        String::from_utf8(out).or_else(|_| self.fail("a string that isn't UTF-8"))
    }

    fn object(&mut self) -> Result<Node, String> {
        let start = self.i;
        self.i += 1;
        let mut members = Vec::new();
        loop {
            self.skip()?;
            match self.at(0) {
                Some(b'}') => {
                    self.i += 1;
                    return Ok(Node { kind: Kind::Object(members), start, end: self.i });
                }
                None => return self.fail("an unclosed object"),
                _ => {}
            }
            let key_start = self.i;
            let key = match self.at(0) {
                Some(b'"' | b'\'') => self.string()?,
                _ => self.word()?,
            };
            self.skip()?;
            if self.at(0) != Some(b':') {
                return self.fail("a missing :");
            }
            self.i += 1;
            let value = self.value()?;
            self.skip()?;
            let comma = if self.at(0) == Some(b',') {
                self.i += 1;
                Some(self.i - 1)
            } else {
                None
            };
            members.push(Member { key, start: key_start, value, comma });
            if comma.is_none() {
                self.skip()?;
                if self.at(0) != Some(b'}') {
                    return self.fail("a missing , or }");
                }
            }
        }
    }

    fn array(&mut self) -> Result<Node, String> {
        let start = self.i;
        self.i += 1;
        let mut items = Vec::new();
        loop {
            self.skip()?;
            match self.at(0) {
                Some(b']') => {
                    self.i += 1;
                    return Ok(Node { kind: Kind::Array(items), start, end: self.i });
                }
                None => return self.fail("an unclosed list"),
                _ => {}
            }
            items.push(self.value()?);
            self.skip()?;
            if self.at(0) == Some(b',') {
                self.i += 1;
            } else {
                self.skip()?;
                if self.at(0) != Some(b']') {
                    return self.fail("a missing , or ]");
                }
            }
        }
    }
}

// Reading the tree.

pub fn member<'n>(object: &'n Node, key: &str) -> Option<&'n Member> {
    match &object.kind {
        Kind::Object(members) => members.iter().rev().find(|one| one.key == key),
        _ => None,
    }
}

/// The value at `path`, a key per object on the way.
pub fn find<'n>(root: &'n Node, path: &[&str]) -> Option<&'n Node> {
    let mut node = root;
    for key in path {
        node = &member(node, key)?.value;
    }
    Some(node)
}

pub fn members(node: &Node) -> &[Member] {
    match &node.kind {
        Kind::Object(members) => members,
        _ => &[],
    }
}

/// A list's strings; None where it isn't a list of strings.
pub fn strings(node: &Node) -> Option<Vec<String>> {
    match &node.kind {
        Kind::Array(items) => items
            .iter()
            .map(|item| match &item.kind {
                Kind::Str(text) => Some(text.clone()),
                _ => None,
            })
            .collect(),
        _ => None,
    }
}

// Writing.

/// The file's own way of writing: its line ending and one level of indentation.
#[derive(Debug, Clone)]
pub struct Layout {
    pub newline: &'static str,
    pub unit: String,
}

pub fn layout(text: &str) -> Layout {
    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut unit: Option<usize> = None;
    for line in text.lines() {
        let lead: String = line.chars().take_while(|c| *c == ' ' || *c == '\t').collect();
        if lead.is_empty() || line.trim().is_empty() {
            continue;
        }
        if lead.starts_with('\t') {
            return Layout { newline, unit: "\t".into() };
        }
        unit = Some(unit.map_or(lead.len(), |old| old.min(lead.len())));
    }
    Layout { newline, unit: " ".repeat(unit.unwrap_or(2).clamp(1, 8)) }
}

/// A string as JSON writes it, which every one of these files reads.
pub fn quote(text: &str) -> String {
    serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into())
}

fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |found| found + 1)
}

/// Whether only blanks come before `at` on its line.
fn starts_line(text: &str, at: usize) -> bool {
    text[line_start(text, at)..at].chars().all(|c| c == ' ' || c == '\t')
}

/// The blanks a line starts with: the line `at` is on.
fn indent_at(text: &str, at: usize) -> String {
    text[line_start(text, at)..].chars().take_while(|c| *c == ' ' || *c == '\t').collect()
}

fn splice(text: &str, start: usize, end: usize, with: &str) -> String {
    format!("{}{with}{}", &text[..start], &text[end..])
}

/// Where a member's line ends: after `from`, past blanks and a `//` comment, the line break's
/// position; None where something else follows on the line.
fn line_end(text: &str, from: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut at = from;
    while matches!(bytes.get(at), Some(b' ' | b'\t')) {
        at += 1;
    }
    if bytes.get(at) == Some(&b'/') && bytes.get(at + 1) == Some(&b'/') {
        while bytes.get(at).is_some_and(|c| *c != b'\n') {
            at += 1;
        }
        if at > from && bytes.get(at - 1) == Some(&b'\r') {
            at -= 1;
        }
        return Some(at);
    }
    match bytes.get(at) {
        Some(b'\r') if bytes.get(at + 1) == Some(&b'\n') => Some(at),
        Some(b'\n') => Some(at),
        None => Some(at),
        _ => None,
    }
}

/// How a value is written: given the indentation of its member's line and the file's layout.
pub type Render<'a> = &'a dyn Fn(&str, &Layout) -> String;

/// A list of strings, one per line below its key.
pub fn string_list(items: &[String]) -> impl Fn(&str, &Layout) -> String + '_ {
    move |indent, layout| {
        if items.is_empty() {
            return "[]".into();
        }
        let nl = layout.newline;
        let inner = format!("{indent}{}", layout.unit);
        let lines: Vec<String> = items.iter().map(|item| format!("{inner}{}", quote(item))).collect();
        format!("[{nl}{}{nl}{indent}]", lines.join(&format!(",{nl}")))
    }
}

/// A list of strings on one line.
pub fn inline_list(items: &[String]) -> impl Fn(&str, &Layout) -> String + '_ {
    move |_, _| format!("[{}]", items.iter().map(|item| quote(item)).collect::<Vec<_>>().join(", "))
}

/// A value written as given, the same at any indentation.
pub fn literal(text: &str) -> impl Fn(&str, &Layout) -> String + '_ {
    move |_, _| text.to_string()
}

/// Objects down `keys`, the last holding `render`'s value.
fn nested(keys: &[&str], indent: &str, layout: &Layout, render: Render) -> String {
    let Some((first, rest)) = keys.split_first() else { return render(indent, layout) };
    let nl = layout.newline;
    let inner = format!("{indent}{}", layout.unit);
    format!("{{{nl}{inner}{}: {}{nl}{indent}}}", quote(first), nested(rest, &inner, layout, render))
}

/// `pairs` (keys and how to write their values) put in at the end of `object`, in its layout.
fn insert(text: &str, object: &Node, layout: &Layout, pairs: &[(String, Render)]) -> String {
    let nl = layout.newline;
    let list = members(object);
    let Some(last) = list.last() else {
        // An empty object: the members go on lines of their own after its `{`.
        let indent = format!("{}{}", indent_at(text, object.start), layout.unit);
        let body: Vec<String> = pairs.iter().map(|(key, render)| format!("{indent}{}: {}", quote(key), render(&indent, layout))).collect();
        let body = body.join(&format!(",{nl}"));
        let inside = &text[object.start + 1..object.end - 1];
        return if inside.trim().is_empty() {
            splice(text, object.start + 1, object.end - 1, &format!("{nl}{body}{nl}{}", indent_at(text, object.start)))
        } else {
            // Only comments inside: they follow the new members. No trailing comma, which plain JSON readers refuse.
            splice(text, object.start + 1, object.start + 1, &format!("{nl}{body}"))
        };
    };
    let has_trailing = last.comma.is_some();
    let after = last.comma.map_or(last.value.end, |comma| comma + 1);
    if !starts_line(text, list[0].start) {
        // An object on one line keeps to one line.
        let body: Vec<String> = pairs.iter().map(|(key, render)| format!("{}: {}", quote(key), render("", layout))).collect();
        let lead = if has_trailing { " " } else { ", " };
        let tail = if has_trailing { "," } else { "" };
        return splice(text, after, after, &format!("{lead}{}{tail}", body.join(", ")));
    }
    let indent = indent_at(text, list[0].start);
    let lines: Vec<String> = pairs.iter().map(|(key, render)| format!("{indent}{}: {}", quote(key), render(&indent, layout))).collect();
    let tail = if has_trailing { "," } else { "" };
    let block = format!("{nl}{}{tail}", lines.join(&format!(",{nl}")));
    let edited = match line_end(text, after) {
        Some(at) => splice(text, at, at, &block),
        None => splice(text, after, after, &block),
    };
    if has_trailing {
        edited
    } else {
        // The member before the new ones gets its comma.
        splice(&edited, last.value.end, last.value.end, ",")
    }
}

fn root_of(text: &str) -> Result<Node, String> {
    match parse(text)? {
        Some(root) if matches!(root.kind, Kind::Object(_)) => Ok(root),
        Some(_) => Err("the file holds something other than an object".into()),
        None => Err("the file is empty".into()),
    }
}

/// An empty file as an object to edit.
fn ensure_object(text: &str) -> String {
    if parse(text).ok().flatten().is_none() {
        let nl = layout(text).newline;
        format!("{text}{{}}{nl}")
    } else {
        text.to_string()
    }
}

/// The text with the value at `path` written by `render`: the value there replaced, or the members
/// on the way to it made. A value on the way that isn't an object is an error.
pub fn set(text: &str, path: &[&str], render: Render) -> Result<String, String> {
    let text = ensure_object(text);
    let layout = layout(&text);
    let root = root_of(&text)?;
    let mut node = &root;
    for (depth, key) in path.iter().enumerate() {
        match member(node, key) {
            Some(found) if depth + 1 == path.len() => {
                let indent = if starts_line(&text, found.start) { indent_at(&text, found.start) } else { String::new() };
                return Ok(splice(&text, found.value.start, found.value.end, &render(&indent, &layout)));
            }
            Some(found) => {
                if !matches!(found.value.kind, Kind::Object(_)) {
                    return Err(format!("`{}` isn't an object", path[..=depth].join(".")));
                }
                node = &found.value;
            }
            None => {
                let rest = &path[depth + 1..];
                let value = |indent: &str, layout: &Layout| nested(rest, indent, layout, render);
                return Ok(insert(&text, node, &layout, &[(key.to_string(), &value)]));
            }
        }
    }
    Err("no key to set".into())
}

/// The text with members `pairs` added at the end of the object at `path`, made where missing.
pub fn append(text: &str, path: &[&str], pairs: &[(String, Render)]) -> Result<String, String> {
    if pairs.is_empty() {
        return Ok(text.to_string());
    }
    let text = ensure_object(text);
    let layout = layout(&text);
    let root = root_of(&text)?;
    match find(&root, path) {
        Some(node) if matches!(node.kind, Kind::Object(_)) => Ok(insert(&text, node, &layout, pairs)),
        Some(_) => Err(format!("`{}` isn't an object", path.join("."))),
        None => {
            let (first, rest) = pairs.split_first().expect("pairs");
            let made = set(&text, &[path, &[first.0.as_str()]].concat(), first.1)?;
            append(&made, path, rest)
        }
    }
}

/// The text without the member at `path`. An object on the way left with nothing in it goes too,
/// but the file's own outer object stays.
pub fn remove(text: &str, path: &[&str]) -> Result<String, String> {
    let Some((key, parent_path)) = path.split_last() else { return Ok(text.to_string()) };
    let Some(root) = parse(text)? else { return Ok(text.to_string()) };
    let Some(parent) = find(&root, parent_path) else { return Ok(text.to_string()) };
    let list = members(parent);
    let Some(index) = list.iter().rposition(|one| one.key == *key) else { return Ok(text.to_string()) };
    let edited = remove_member(text, list, index);
    if parent_path.is_empty() {
        return Ok(edited);
    }
    let left = parse(&edited)?.and_then(|root| find(&root, parent_path).map(|node| members(node).is_empty() && matches!(node.kind, Kind::Object(_))));
    if left == Some(true) {
        remove(&edited, parent_path)
    } else {
        Ok(edited)
    }
}

fn remove_member(text: &str, list: &[Member], index: usize) -> String {
    let one = &list[index];
    let before = index.checked_sub(1).and_then(|at| list[at].comma);
    let end = one.comma.map_or(one.value.end, |comma| comma + 1);
    if starts_line(text, one.start) {
        // The member's whole lines go, when nothing else is on them.
        if let Some(at) = line_end(text, end).filter(|at| text[end..*at].trim().is_empty()) {
            let start = line_start(text, one.start);
            let end = if text[at..].starts_with("\r\n") { at + 2 } else if text[at..].starts_with('\n') { at + 1 } else { at };
            let edited = splice(text, start, end, "");
            return match (one.comma, before) {
                // The last member had no comma: the one before it gives up its own.
                (None, Some(comma)) => splice(&edited, comma, comma + 1, ""),
                _ => edited,
            };
        }
    }
    match (one.comma, before) {
        // On one line: from the comma before it, or through its own comma and the blanks after.
        (None, Some(comma)) => splice(text, comma, one.value.end, ""),
        (Some(comma), _) => {
            let mut end = comma + 1;
            while matches!(text.as_bytes().get(end), Some(b' ' | b'\t')) {
                end += 1;
            }
            splice(text, one.start, end, "")
        }
        (None, None) => splice(text, one.start, one.value.end, ""),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETTINGS: &str = "{\n  // the person's own note\n  \"ui\": { \"theme\": \"Default\" },\n  \"skills\": {\n    \"enabled\": true\n  }\n}\n";

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|one| one.to_string()).collect()
    }

    #[test]
    fn reads_json5_with_comments_and_unquoted_keys() {
        let text = "// note\n{ skills: { entries: { 'a-b': { enabled: false, }, }, }, /* x */ n: -1.5e3, }";
        let root = parse(text).unwrap().unwrap();
        let entry = find(&root, &["skills", "entries", "a-b", "enabled"]).unwrap();
        assert_eq!(entry.kind, Kind::Bool(false));
        assert_eq!(value(text).unwrap()["skills"]["entries"]["a-b"]["enabled"], false);
        assert!(parse("{ \"a\": 1 \"b\": 2 }").is_err());
        assert!(parse("{ /* open").is_err());
        assert_eq!(parse("  // only a comment\n").unwrap(), None);
    }

    #[test]
    fn sets_a_list_inside_an_object_and_keeps_the_rest() {
        let names = list(&["beta", "loop"]);
        let edited = set(SETTINGS, &["skills", "disabled"], &string_list(&names)).unwrap();
        assert_eq!(
            edited,
            "{\n  // the person's own note\n  \"ui\": { \"theme\": \"Default\" },\n  \"skills\": {\n    \"enabled\": true,\n    \"disabled\": [\n      \"beta\",\n      \"loop\"\n    ]\n  }\n}\n"
        );
        // Again: the list is replaced in place.
        let again = set(&edited, &["skills", "disabled"], &string_list(&list(&["gamma"]))).unwrap();
        assert!(again.contains("\"disabled\": [\n      \"gamma\"\n    ]"), "{again}");
        // Taken out: the file is as it was.
        assert_eq!(remove(&again, &["skills", "disabled"]).unwrap(), SETTINGS);
    }

    #[test]
    fn makes_the_objects_on_the_way() {
        let edited = set("{\n  \"model\": \"x\"\n}\n", &["skills", "disabled"], &string_list(&list(&["a"]))).unwrap();
        assert_eq!(edited, "{\n  \"model\": \"x\",\n  \"skills\": {\n    \"disabled\": [\n      \"a\"\n    ]\n  }\n}\n");
        assert_eq!(remove(&edited, &["skills", "disabled"]).unwrap(), "{\n  \"model\": \"x\"\n}\n");
        // An empty or missing file.
        let made = set("", &["skills", "disabled"], &string_list(&list(&["a"]))).unwrap();
        assert_eq!(value(&made).unwrap()["skills"]["disabled"][0], "a");
        let made = set("{}", &["a"], &literal("1")).unwrap();
        assert_eq!(made, "{\n  \"a\": 1\n}");
    }

    #[test]
    fn keeps_tabs_crlf_and_a_trailing_comment() {
        let text = "{\r\n\t\"a\": 1 // why\r\n}\r\n";
        let edited = set(text, &["b"], &literal("2")).unwrap();
        assert_eq!(edited, "{\r\n\t\"a\": 1, // why\r\n\t\"b\": 2\r\n}\r\n");
        assert_eq!(remove(&edited, &["b"]).unwrap(), text);
    }

    #[test]
    fn appends_after_a_trailing_comma_in_json5() {
        let text = "{\n  skills: {\n    entries: {\n      peekaboo: { enabled: true },\n    },\n  },\n}\n";
        let edited = append(text, &["skills", "entries"], &[("beta".into(), &literal("{ \"enabled\": false }")), ("github".into(), &literal("{ \"enabled\": false }"))]).unwrap();
        assert_eq!(
            edited,
            "{\n  skills: {\n    entries: {\n      peekaboo: { enabled: true },\n      \"beta\": { \"enabled\": false },\n      \"github\": { \"enabled\": false },\n    },\n  },\n}\n"
        );
        let back = remove(&remove(&edited, &["skills", "entries", "github"]).unwrap(), &["skills", "entries", "beta"]).unwrap();
        assert_eq!(back, text);
    }

    #[test]
    fn one_line_objects_stay_on_one_line() {
        let text = "{ \"permission\": { \"skill\": { \"*\": \"allow\" } } }";
        let edited = append(text, &["permission", "skill"], &[("beta".into(), &literal("\"deny\""))]).unwrap();
        assert_eq!(edited, "{ \"permission\": { \"skill\": { \"*\": \"allow\", \"beta\": \"deny\" } } }");
        assert_eq!(remove(&edited, &["permission", "skill", "beta"]).unwrap(), "{ \"permission\": { \"skill\": { \"*\": \"allow\" } } }");
    }

    #[test]
    fn an_object_emptied_by_a_removal_goes_too() {
        let text = "{\n  \"a\": 1,\n  \"permission\": {\n    \"skill\": {\n      \"beta\": \"deny\"\n    }\n  }\n}\n";
        assert_eq!(remove(text, &["permission", "skill", "beta"]).unwrap(), "{\n  \"a\": 1\n}\n");
    }

    #[test]
    fn a_value_on_the_way_that_isnt_an_object_is_refused() {
        assert!(set("{ \"skills\": [] }", &["skills", "disabled"], &literal("[]")).is_err());
        assert!(append("{ \"permission\": \"allow\" }", &["permission", "skill"], &[("a".into(), &literal("\"deny\""))]).is_err());
        assert!(set("[1, 2]", &["a"], &literal("1")).is_err());
    }

    #[test]
    fn strings_with_escapes_and_odd_keys() {
        let text = r#"{ "a\"b": ["xé", 'y\'z'], "😀": 1 }"#;
        let root = parse(text).unwrap().unwrap();
        assert_eq!(strings(&find(&root, &["a\"b"]).unwrap()).unwrap(), list(&["xé", "y'z"]));
        assert!(member(&root, "😀").is_some());
        let edited = set(text, &["new key"], &string_list(&list(&["q\"uote"]))).unwrap();
        assert_eq!(value(&edited).unwrap()["new key"][0], "q\"uote");
    }
}
