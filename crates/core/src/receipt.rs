mod checked;
mod code;

use crate::{storage::Drafted, tool::Sandbox};
use protocol::{Basis, Mark, ReceiptItem};
use sha2::{Digest, Sha256};
use std::{cell::LazyCell, collections::BTreeSet};

pub(crate) fn draft_hash(files: &[(String, Option<Vec<u8>>)]) -> String {
    let mut ordered: Vec<_> = files.iter().collect();
    ordered.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hash = Sha256::new();
    for (path, content) in ordered {
        for part in [Some(path.as_bytes()), content.as_deref()] {
            hash.update(part.map_or(u64::MAX, |p| p.len() as u64).to_le_bytes());
            hash.update(part.unwrap_or_default());
        }
    }
    hash.finalize()
        .iter()
        .fold(String::with_capacity(64), |hex, byte| {
            format!("{hex}{byte:02x}")
        })
}

const CODE: [&str; 9] = [
    ".rs", ".py", ".js", ".jsx", ".ts", ".tsx", ".mjs", ".go", ".java",
];

type Others<'a> = LazyCell<Vec<(String, String)>, Box<dyn FnOnce() -> Vec<(String, String)> + 'a>>;

pub(crate) fn coded(path: &str) -> bool {
    CODE.iter().any(|end| path.ends_with(end))
}

pub(crate) struct Before<'a> {
    pub path: &'a str,
    pub before: Option<&'a [u8]>,
    pub after: Option<&'a [u8]>,
}

fn flag(text: String, path: &str) -> ReceiptItem {
    ReceiptItem {
        mark: Some(Mark::Risk),
        skipped: false,
        text,
        details: vec![format!("in {path}")],
        basis: Basis::Seen,
        quote: None,
        source: None,
    }
}

fn serious(text: String, path: &str) -> ReceiptItem {
    ReceiptItem {
        mark: Some(Mark::Serious),
        ..flag(text, path)
    }
}

fn text(bytes: Option<&[u8]>) -> &str {
    bytes
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
}

fn packages(path: &str, source: &str) -> Option<BTreeSet<String>> {
    let file = path.rsplit('/').next().unwrap_or(path);
    let first = |line: &str| {
        line.trim()
            .split(|c: char| !(c.is_alphanumeric() || "-_./@".contains(c)))
            .next()
            .unwrap_or_default()
            .to_lowercase()
    };
    let mut found = BTreeSet::new();
    if file.starts_with("requirements") && file.ends_with(".txt") {
        found.extend(
            source
                .lines()
                .filter(|line| !line.trim_start().starts_with(['#', '-']))
                .map(first),
        );
    } else if file == "package.json" {
        let json: serde_json::Value = serde_json::from_str(source).ok()?;
        for (key, value) in json.as_object()? {
            if key.ends_with("ependencies") {
                found.extend(
                    value
                        .as_object()
                        .into_iter()
                        .flat_map(|o| o.keys().cloned()),
                );
            }
        }
    } else if file == "Cargo.toml" || file == "pyproject.toml" {
        listed(
            &source.parse::<toml::Table>().ok()?,
            false,
            &first,
            &mut found,
        );
    } else if file == "go.mod" {
        let mut inside = false;
        for line in source.lines().map(str::trim) {
            if line == "require (" {
                inside = true;
            } else if line == ")" {
                inside = false;
            } else if let Some(one) = line.strip_prefix("require ") {
                found.insert(first(one));
            } else if inside {
                found.insert(first(line));
            }
        }
    } else if file == "Gemfile" {
        found.extend(
            source
                .lines()
                .filter_map(|line| line.trim().strip_prefix("gem "))
                .map(|rest| first(rest.trim_start_matches(['\'', '"']))),
        );
    } else {
        return None;
    }
    found.remove("");
    Some(found)
}

fn listed(
    table: &toml::Table,
    inside: bool,
    first: &dyn Fn(&str) -> String,
    found: &mut BTreeSet<String>,
) {
    for (key, value) in table {
        let holds = key.ends_with("dependencies");
        match value {
            toml::Value::Table(inner) if holds && key != "optional-dependencies" => {
                found.extend(inner.keys().cloned());
            }
            toml::Value::Table(inner) => {
                listed(
                    inner,
                    inside || key == "optional-dependencies",
                    first,
                    found,
                );
            }
            toml::Value::Array(items) if holds || inside => {
                found.extend(items.iter().filter_map(|item| item.as_str()).map(first));
            }
            _ => {}
        }
    }
}

fn added(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let had: BTreeSet<String> = files
        .iter()
        .filter_map(|file| packages(file.path, text(file.before)))
        .flatten()
        .collect();
    let mut items = Vec::new();
    for file in files {
        for package in packages(file.path, text(file.after)).unwrap_or_default() {
            if !had.contains(&package) {
                items.push(flag(format!("new dependency: {package}"), file.path));
            }
        }
    }
    items
}

pub(crate) fn seen<'a>(
    files: &[Before<'_>],
    others: impl FnOnce() -> Vec<(String, String)> + 'a,
) -> Vec<ReceiptItem> {
    let others: Others<'a> = LazyCell::new(Box::new(others));
    let mut items = checked::weakened(files);
    items.extend(checked::replaced(files));
    items.extend(checked::mocked(files, &others));
    items.extend(code::removed(files, &others));
    items.extend(code::duplicated(files));
    items.extend(added(files));
    items.extend(code::reshaped(files));
    items
}

pub(crate) fn of_draft(sandbox: &Sandbox, files: &[Drafted]) -> Vec<ReceiptItem> {
    let changed: Vec<_> = files
        .iter()
        .map(|file| Before {
            path: &file.path,
            before: file.base.as_deref(),
            after: file.content.as_deref(),
        })
        .collect();
    seen(&changed, || sandbox.sources())
}

#[cfg(test)]
mod tests;
