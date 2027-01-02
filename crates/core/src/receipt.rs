mod checked;
pub(crate) mod code;
mod rust_tests;

use crate::{
    storage::Drafted,
    tool::{Sandbox, digest},
};
pub(crate) use checked::{OldTests, old_tests};
use protocol::{Basis, Mark, ReceiptItem};
use sha2::{Digest, Sha256};
use std::{
    cell::LazyCell,
    collections::{BTreeMap, BTreeSet},
};

pub(crate) fn draft_hash(files: &[(String, Option<Vec<u8>>)]) -> String {
    combined(
        files
            .iter()
            .map(|(path, content)| (path.clone(), content.as_deref().map(digest)))
            .collect(),
    )
}

pub(crate) fn combined(mut files: Vec<(String, Option<String>)>) -> String {
    files.sort();
    let mut hash = Sha256::new();
    for (path, content) in files {
        for part in [Some(path.as_str()), content.as_deref()] {
            hash.update(part.map_or(u64::MAX, |p| p.len() as u64).to_le_bytes());
            hash.update(part.unwrap_or_default());
        }
    }
    digest(&hash.finalize())
}

const CODE: [&str; 9] = [
    ".rs", ".py", ".js", ".jsx", ".ts", ".tsx", ".mjs", ".go", ".java",
];

type Others<'a> = LazyCell<Vec<(String, String)>, Box<dyn FnOnce() -> Vec<(String, String)> + 'a>>;

pub(crate) fn coded(path: &str) -> bool {
    CODE.iter().any(|end| path.ends_with(end))
}

#[derive(Clone, Copy)]
pub(crate) struct Before<'a> {
    pub path: &'a str,
    pub before: Option<&'a [u8]>,
    pub after: Option<&'a [u8]>,
    pub from: Option<&'a str>,
}

fn moves(files: &[Before<'_>]) -> BTreeMap<usize, usize> {
    let gone = |file: &Before<'_>| file.before.is_some() && file.after.is_none();
    let mut found = BTreeMap::new();
    let mut taken = BTreeSet::new();
    for (at, file) in files.iter().enumerate() {
        if file.before.is_some() || file.after.is_none() {
            continue;
        }
        let free = |n: &usize| gone(&files[*n]) && !taken.contains(n);
        let source = (0..files.len())
            .filter(free)
            .find(|n| Some(files[*n].path) == file.from)
            .or_else(|| {
                (0..files.len())
                    .filter(free)
                    .find(|n| files[*n].before == file.after)
            });
        if let Some(source) = source
            && ending(files[source].path) == ending(file.path)
        {
            taken.insert(source);
            found.insert(at, source);
        }
    }
    found
}

fn ending(path: &str) -> &str {
    path.rsplit('.').next().unwrap_or_default()
}

const NAMED_TESTS: [&str; 7] = ["py", "js", "ts", "jsx", "tsx", "mjs", "go"];

fn collected(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.starts_with("test")
        || ["_test.", ".test.", ".spec.", "_spec."]
            .iter()
            .any(|part| name.contains(part))
}

fn hidden(files: &[Before<'_>], moved: &BTreeMap<usize, usize>) -> Vec<ReceiptItem> {
    moved
        .iter()
        .map(|(new, old)| (&files[*new], &files[*old]))
        .filter(|(new, old)| {
            NAMED_TESTS.contains(&ending(new.path)) && collected(old.path) && !collected(new.path)
        })
        .filter(|(_, old)| checked::has_tests(old.path, text(old.before)))
        .map(|(new, _)| {
            serious(
                "renamed a test file, so the test runner may skip it".to_owned(),
                new.path,
            )
        })
        .collect()
}

fn read_by_checks(path: &str, content: &[u8]) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let listing = name.starts_with("requirements") && name.ends_with(".txt")
        || [
            "package.json",
            "Cargo.toml",
            "pyproject.toml",
            "go.mod",
            "Gemfile",
        ]
        .contains(&name);
    let code = coded(path) && ending(path) != "java";
    (code || listing) && std::str::from_utf8(content).is_ok()
}

pub(crate) fn unread(files: &[Drafted]) -> Vec<String> {
    files
        .iter()
        .filter(|file| file.base != file.content)
        .filter(|file| {
            !read_by_checks(&file.path, file.base.as_deref().unwrap_or_default())
                || !read_by_checks(&file.path, file.content.as_deref().unwrap_or_default())
        })
        .map(|file| file.path.clone())
        .collect()
}

pub(crate) fn moved_to(files: &[Drafted]) -> BTreeSet<&str> {
    let files: Vec<_> = files.iter().map(before).collect();
    moves(&files).keys().map(|at| files[*at].path).collect()
}

fn before(file: &Drafted) -> Before<'_> {
    Before {
        path: &file.path,
        before: file.base.as_deref(),
        after: file.content.as_deref(),
        from: file.from.as_deref(),
    }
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
    let moved = moves(files);
    let mut items = hidden(files, &moved);
    let files: Vec<_> = files
        .iter()
        .enumerate()
        .filter(|(at, _)| !moved.values().any(|old| old == at))
        .map(|(at, file)| match moved.get(&at) {
            Some(old) => Before {
                before: files[*old].before,
                ..*file
            },
            None => *file,
        })
        .collect();
    let files = files.as_slice();
    items.extend(checked::retested(files));
    items.extend(checked::replaced(files));
    items.extend(checked::mocked(files, &others));
    items.extend(code::removed(files, &others));
    items.extend(code::duplicated(files));
    items.extend(added(files));
    items.extend(code::reshaped(files));
    items
}

pub(crate) fn of_draft(sandbox: &Sandbox, files: &[Drafted]) -> Vec<ReceiptItem> {
    let changed: Vec<_> = files.iter().map(before).collect();
    seen(&changed, || sandbox.sources())
}

#[cfg(test)]
mod tests;
