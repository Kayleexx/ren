use regex::Regex;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const MAX_BYTES: u64 = 64 * 1024;
const MAX_RULES: usize = 500;

struct Rule {
    pattern: Regex,
    keep: bool,
    directories: bool,
}

pub(super) struct Ignore {
    base: PathBuf,
    rules: Vec<Rule>,
}

pub(super) type Chain = Vec<Arc<Ignore>>;

fn translate(glob: &str) -> String {
    let mut out = String::new();
    let mut chars = glob.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' if chars.peek() == Some(&'*') => {
                chars.next();
                if chars.peek() == Some(&'/') {
                    chars.next();
                    out.push_str("(?:.*/)?");
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => {
                out.push('[');
                if chars.peek() == Some(&'!') {
                    chars.next();
                    out.push('^');
                }
                for inner in chars.by_ref() {
                    if inner == ']' {
                        break;
                    }
                    if inner == '\\' {
                        out.push('\\');
                    }
                    out.push(inner);
                }
                out.push(']');
            }
            '\\' => {
                if let Some(literal) = chars.next() {
                    out.push_str(&regex::escape(&literal.to_string()));
                }
            }
            other => out.push_str(&regex::escape(&other.to_string())),
        }
    }
    out
}

fn rule(line: &str) -> Option<Rule> {
    let line = line.trim_end();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (keep, line) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let (directories, line) = match line.strip_suffix('/') {
        Some(rest) => (true, rest),
        None => (false, line),
    };
    let anchored = line.contains('/');
    let body = translate(line.strip_prefix('/').unwrap_or(line));
    let depth = if anchored { "" } else { "(?:.*/)?" };
    let pattern = Regex::new(&format!("^{depth}{body}$")).ok()?;
    Some(Rule {
        pattern,
        keep,
        directories,
    })
}

impl Ignore {
    pub(super) fn parse(base: PathBuf, text: &str) -> Option<Arc<Self>> {
        let rules: Vec<Rule> = text.lines().filter_map(rule).take(MAX_RULES).collect();
        (!rules.is_empty()).then(|| Arc::new(Self { base, rules }))
    }

    fn verdict(&self, path: &Path, directory: bool) -> Option<bool> {
        let relative = if self.base == Path::new(".") {
            path
        } else {
            path.strip_prefix(&self.base).ok()?
        };
        let text = relative.to_str()?;
        self.rules
            .iter()
            .rev()
            .find(|rule| (directory || !rule.directories) && rule.pattern.is_match(text))
            .map(|rule| !rule.keep)
    }
}

pub(super) fn ignored(chain: &Chain, path: &Path, directory: bool) -> bool {
    chain
        .iter()
        .rev()
        .find_map(|ignore| ignore.verdict(path, directory))
        .unwrap_or(false)
}
