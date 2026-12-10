//! Parser for Bell Linux `.bell` config files.
//!
//! # Syntax
//!
//! ```text
//! # comments start with #
//! hostname /
//!   pompompurin
//! /
//!
//! timezone / America/New_York /     # one-liner form
//!
//! pkgs /
//!   firefox:gurt;pacman
//!   tstshell:gurt
//!   htop
//! /
//!
//! user /                            # blocks can nest
//!   name /
//!     clearly124
//!   /
//! /
//! ```
//!
//! * `key /` opens a block, a line that is only `/` closes it.
//! * `key / value /` is the one-line form of a block with a single value.
//! * Every other non-empty line inside a block is a value (trimmed).
//! * `#` starts a comment when it begins a line or follows whitespace.
//! * A value that must literally be `/` is written `\/`.

use std::fmt;

pub mod apply;

/// A value line or a nested block.
#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Value { text: String, line: usize },
    Block(Block),
}

/// `key / ... /`
#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub key: String,
    pub line: usize,
    pub items: Vec<Item>,
}

impl Block {
    /// All plain values in this block, in order.
    pub fn values(&self) -> impl Iterator<Item = &str> {
        self.items.iter().filter_map(|i| match i {
            Item::Value { text, .. } => Some(text.as_str()),
            _ => None,
        })
    }

    /// Nested blocks with this key.
    pub fn blocks<'a>(&'a self, key: &'a str) -> impl Iterator<Item = &'a Block> {
        self.items.iter().filter_map(move |i| match i {
            Item::Block(b) if b.key == key => Some(b),
            _ => None,
        })
    }

    /// The block's single value, or an error if it has zero or several.
    pub fn single(&self) -> Result<&str, Error> {
        if let Some(Item::Block(nb)) = self.items.iter().find(|i| matches!(i, Item::Block(_))) {
            return Err(Error::new(
                nb.line,
                format!("`{}` ended up inside `{}` (did you forget a `/` to close `{}`?)", nb.key, self.key, self.key),
            ));
        }
        let mut v = self.values();
        match (v.next(), v.next()) {
            (Some(x), None) => Ok(x),
            (None, _) => Err(Error::new(self.line, format!("`{}` needs a value", self.key))),
            _ => Err(Error::new(self.line, format!("`{}` takes exactly one value", self.key))),
        }
    }
}

/// A whole parsed `.bell` file.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
}

impl Document {
    pub fn get(&self, key: &str) -> Option<&Block> {
        self.blocks.iter().find(|b| b.key == key)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Error {
    pub line: usize,
    pub msg: String,
}

impl Error {
    fn new(line: usize, msg: impl Into<String>) -> Self {
        Error { line, msg: msg.into() }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.msg)
    }
}

impl std::error::Error for Error {}

fn strip_comment(line: &str) -> &str {
    let b = line.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        if c == b'#' && (i == 0 || b[i - 1].is_ascii_whitespace()) {
            return &line[..i];
        }
    }
    line
}

fn valid_key(k: &str) -> bool {
    !k.is_empty()
        && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

enum Line<'a> {
    Open(&'a str),
    Inline(&'a str, &'a str),
    Close,
    Value(String),
}

fn classify(raw: &str, n: usize) -> Result<Option<Line<'_>>, Error> {
    let s = strip_comment(raw).trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s == "/" {
        return Ok(Some(Line::Close));
    }
    if let Some(key) = s.strip_suffix('/') {
        let key = key.trim_end();
        // `key / value /`
        if let Some((k, v)) = key.split_once(" /") {
            let (k, v) = (k.trim(), v.trim());
            if valid_key(k) && !v.is_empty() {
                return Ok(Some(Line::Inline(k, v)));
            }
        }
        // `key /`
        if valid_key(key) {
            return Ok(Some(Line::Open(key)));
        }
        // looks like an opener (`word /`) but the key has bad characters
        if s.ends_with(" /") && !key.is_empty() && !key.contains(char::is_whitespace) && !key.contains('/') {
            return Err(Error::new(n, format!("invalid key `{key}` (use letters, digits, _ - .)")));
        }
    }
    let v = if s == "\\/" { "/".to_string() } else { s.to_string() };
    Ok(Some(Line::Value(v)))
}

/// Parse `.bell` source into a [`Document`].
pub fn parse(src: &str) -> Result<Document, Error> {
    let mut stack: Vec<Block> = Vec::new();
    let mut doc = Document::default();

    for (i, raw) in src.lines().enumerate() {
        let n = i + 1;
        match classify(raw, n)? {
            None => {}
            Some(Line::Open(k)) => stack.push(Block { key: k.into(), line: n, items: vec![] }),
            Some(Line::Inline(k, v)) => {
                let b = Block {
                    key: k.into(),
                    line: n,
                    items: vec![Item::Value { text: v.into(), line: n }],
                };
                match stack.last_mut() {
                    Some(p) => p.items.push(Item::Block(b)),
                    None => doc.blocks.push(b),
                }
            }
            Some(Line::Close) => {
                let b = stack
                    .pop()
                    .ok_or_else(|| Error::new(n, "stray `/` with no open block"))?;
                match stack.last_mut() {
                    Some(p) => p.items.push(Item::Block(b)),
                    None => doc.blocks.push(b),
                }
            }
            Some(Line::Value(v)) => match stack.last_mut() {
                Some(p) => p.items.push(Item::Value { text: v, line: n }),
                None => {
                    return Err(Error::new(
                        n,
                        format!("value `{v}` is outside any block (did you forget `key /`?)"),
                    ))
                }
            },
        }
    }

    if let Some(b) = stack.pop() {
        return Err(Error::new(b.line, format!("block `{}` is never closed with `/`", b.key)));
    }
    Ok(doc)
}

/// A package entry like `firefox:gurt;pacman`.
#[derive(Debug, Clone, PartialEq)]
pub struct Pkg {
    pub name: String,
    /// Repo the package comes from (`gurt` if not given).
    pub repo: String,
    /// Which source's build to use inside the repo (`None` = repo default).
    pub build: Option<String>,
}

impl Pkg {
    pub fn parse(s: &str, line: usize) -> Result<Pkg, Error> {
        let (left, build) = match s.split_once(';') {
            Some((l, b)) => (l, Some(b.trim())),
            None => (s, None),
        };
        let (name, repo) = match left.split_once(':') {
            Some((n, r)) => (n.trim(), r.trim()),
            None => (left.trim(), "gurt"),
        };
        let ok = |x: &str| valid_key(x);
        if !ok(name) {
            return Err(Error::new(line, format!("bad package name in `{s}`")));
        }
        if !ok(repo) {
            return Err(Error::new(line, format!("bad repo in `{s}`")));
        }
        if let Some(b) = build {
            if !ok(b) {
                return Err(Error::new(line, format!("bad build source in `{s}`")));
            }
        }
        Ok(Pkg { name: name.into(), repo: repo.into(), build: build.map(String::from) })
    }
}

impl fmt::Display for Pkg {
    /// Canonical form: `name:repo` or `name:repo;build`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.name, self.repo)?;
        if let Some(b) = &self.build {
            write!(f, ";{b}")?;
        }
        Ok(())
    }
}

/// A `user / ... /` block.
#[derive(Debug, Clone, PartialEq)]
pub struct User {
    pub name: String,
    /// Login shell, e.g. `tstshell` or `/bin/bash`.
    pub shell: Option<String>,
    /// Extra groups, one per line in a `groups /` block.
    pub groups: Vec<String>,
    pub line: usize,
}

/// Top-level keys that can appear more than once.
const REPEATABLE: &[&str] = &["pkgs", "user", "services"];
/// Top-level keys `load` understands. Others are kept in `doc` but flagged.
pub const KNOWN_KEYS: &[&str] = &["hostname", "timezone", "pkgs", "user", "services"];

/// Typed view of a system config, built on top of [`Document`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Config {
    pub hostname: Option<String>,
    pub timezone: Option<String>,
    pub pkgs: Vec<Pkg>,
    pub users: Vec<User>,
    /// OpenRC services to enable in the default runlevel.
    pub services: Vec<String>,
    pub doc: Document,
}

impl Config {
    /// Top-level blocks this version of bell doesn't know about.
    pub fn unknown_keys(&self) -> impl Iterator<Item = &Block> {
        self.doc.blocks.iter().filter(|b| !KNOWN_KEYS.contains(&b.key.as_str()))
    }
}

fn parse_user(b: &Block) -> Result<User, Error> {
    let one = |k: &str| -> Result<Option<String>, Error> {
        let mut it = b.blocks(k);
        match (it.next(), it.next()) {
            (None, _) => Ok(None),
            (Some(x), None) => Ok(Some(x.single()?.to_string())),
            (Some(_), Some(y)) => Err(Error::new(y.line, format!("`{k}` set twice in user"))),
        }
    };
    let name = one("name")?.ok_or_else(|| Error::new(b.line, "`user` needs a `name`"))?;
    let ok_name = name.len() <= 32
        && name.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'));
    if !ok_name {
        return Err(Error::new(b.line, format!("bad username `{name}` (lowercase, digits, _ -)")));
    }
    let mut groups = Vec::new();
    for g in b.blocks("groups") {
        for v in g.values() {
            for part in v.split_whitespace() {
                groups.push(part.to_string());
            }
        }
    }
    if let Some(v) = b.values().next() {
        let line = b.items.iter().find_map(|i| match i {
            Item::Value { line, .. } => Some(*line),
            _ => None,
        });
        return Err(Error::new(line.unwrap_or(b.line), format!("stray value `{v}` in user (put it in a block like `name / {v} /`)")));
    }
    Ok(User { name, shell: one("shell")?, groups, line: b.line })
}

/// Parse and validate a system `.bell` file.
pub fn load(src: &str) -> Result<Config, Error> {
    let doc = parse(src)?;
    let mut cfg = Config::default();

    let mut seen = std::collections::HashMap::new();
    for b in &doc.blocks {
        if let Some(&first) = seen.get(b.key.as_str()) {
            if !REPEATABLE.contains(&b.key.as_str()) {
                return Err(Error::new(
                    b.line,
                    format!("`{}` already set on line {first}", b.key),
                ));
            }
        } else {
            seen.insert(b.key.as_str(), b.line);
        }
    }

    if let Some(t) = doc.get("timezone") {
        let tz = t.single()?;
        let ok = !tz.starts_with('/')
            && !tz.split('/').any(|p| p.is_empty() || p == "." || p == "..")
            && tz.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'));
        if !ok {
            return Err(Error::new(t.line, format!("bad timezone `{tz}` (like America/New_York)")));
        }
        cfg.timezone = Some(tz.into());
    }

    for b in doc.blocks.iter().filter(|b| b.key == "user") {
        let u = parse_user(b)?;
        if let Some(prev) = cfg.users.iter().find(|p| p.name == u.name) {
            return Err(Error::new(u.line, format!("user `{}` already defined on line {}", u.name, prev.line)));
        }
        cfg.users.push(u);
    }

    if let Some(h) = doc.get("hostname") {
        let h = h.single()?;
        if h.len() > 63 || !h.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
            return Err(Error::new(
                doc.get("hostname").unwrap().line,
                format!("hostname `{h}` must be letters, digits and -, max 63 chars"),
            ));
        }
        cfg.hostname = Some(h.into());
    }

    for b in doc.blocks.iter().filter(|b| b.key == "pkgs") {
        for item in &b.items {
            match item {
                Item::Value { text, line } => {
                    let p = Pkg::parse(text, *line)?;
                    if cfg.pkgs.iter().any(|q| q.name == p.name) {
                        return Err(Error::new(*line, format!("package `{}` listed twice", p.name)));
                    }
                    cfg.pkgs.push(p)
                }
                Item::Block(nb) => {
                    return Err(Error::new(nb.line, "`pkgs` can't contain nested blocks"))
                }
            }
        }
    }

    for b in doc.blocks.iter().filter(|b| b.key == "services") {
        for item in &b.items {
            match item {
                Item::Value { text, line } => {
                    for name in text.split_whitespace() {
                        if !valid_key(name) {
                            return Err(Error::new(*line, format!("bad service name `{name}`")));
                        }
                        if cfg.services.iter().any(|s| s == name) {
                            return Err(Error::new(*line, format!("service `{name}` listed twice")));
                        }
                        cfg.services.push(name.to_string());
                    }
                }
                Item::Block(nb) => {
                    return Err(Error::new(nb.line, "`services` can't contain nested blocks"))
                }
            }
        }
    }

    cfg.doc = doc;
    Ok(cfg)
}

fn json_str(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

fn block_json(b: &Block, out: &mut String) {
    out.push_str("{\"key\":");
    json_str(&b.key, out);
    out.push_str(&format!(",\"line\":{},\"items\":[", b.line));
    for (i, it) in b.items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        match it {
            Item::Value { text, .. } => json_str(text, out),
            Item::Block(nb) => block_json(nb, out),
        }
    }
    out.push_str("]}");
}

impl Document {
    /// Dump as JSON (no deps).
    pub fn to_json(&self) -> String {
        let mut out = String::from("[");
        for (i, b) in self.blocks.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            block_json(b, &mut out);
        }
        out.push(']');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# my system
hostname /
  pompompurin
/

timezone / America/New_York /

pkgs /
  firefox:gurt;pacman   # GURT's pacman-sourced build
  tstshell:gurt
  htop
/

services /
  sshd
  NetworkManager
/

user /
  name /
    clearly124
  /
  shell / tstshell /
/
";

    #[test]
    fn parses_sample() {
        let cfg = load(SAMPLE).unwrap();
        assert_eq!(cfg.hostname.as_deref(), Some("pompompurin"));
        assert_eq!(cfg.pkgs.len(), 3);
        assert_eq!(
            cfg.pkgs[0],
            Pkg { name: "firefox".into(), repo: "gurt".into(), build: Some("pacman".into()) }
        );
        assert_eq!(cfg.pkgs[2].repo, "gurt");
        assert_eq!(cfg.services, ["sshd", "NetworkManager"]);
        assert_eq!(cfg.doc.get("timezone").unwrap().single().unwrap(), "America/New_York");
        let user = cfg.doc.get("user").unwrap();
        assert_eq!(user.blocks("name").next().unwrap().single().unwrap(), "clearly124");
        assert_eq!(user.blocks("shell").next().unwrap().single().unwrap(), "tstshell");
    }

    #[test]
    fn values_with_slashes_are_fine() {
        let d = parse("path /\n/usr/bin\n\\/\n/").unwrap();
        let v: Vec<_> = d.blocks[0].values().collect();
        assert_eq!(v, ["/usr/bin", "/"]);
    }

    #[test]
    fn unclosed_block() {
        let e = parse("hostname /\n  x\n").unwrap_err();
        assert_eq!(e.line, 1);
        assert!(e.msg.contains("never closed"));
    }

    #[test]
    fn forgotten_close_swallowed_by_later_slash() {
        let e = load("hostname /\n  a\ntimezone / UTC /\n/").unwrap_err();
        assert_eq!(e.line, 3);
        assert!(e.msg.contains("forget"));
    }

    #[test]
    fn stray_close() {
        assert_eq!(parse("/").unwrap_err().line, 1);
    }

    #[test]
    fn value_outside_block() {
        assert!(parse("pompompurin").unwrap_err().msg.contains("outside"));
    }

    #[test]
    fn duplicate_key() {
        let e = load("hostname / a /\nhostname / b /").unwrap_err();
        assert_eq!(e.line, 2);
    }

    #[test]
    fn bad_hostname() {
        assert!(load("hostname / no spaces allowed /").is_err());
    }

    #[test]
    fn hash_inside_value_kept() {
        let d = parse("x /\n  a#b\n/").unwrap();
        assert_eq!(d.blocks[0].single().unwrap(), "a#b");
    }

    #[test]
    fn json_dump() {
        let d = parse("a / b /").unwrap();
        assert_eq!(d.to_json(), r#"[{"key":"a","line":1,"items":["b"]}]"#);
    }
}
