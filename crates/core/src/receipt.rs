use crate::check::test_file;
use protocol::{Basis, Mark, ReceiptItem};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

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
const SKIPS: [&str; 9] = [
    "#[ignore",
    "@unittest.skip",
    "@pytest.mark.skip",
    "@pytest.mark.xfail",
    "pytest.skip(",
    "self.skipTest(",
    "t.Skip(",
    "it.skip(",
    "test.skip(",
];
const PREFIXES: [&str; 6] = [
    "pub(crate) ",
    "pub ",
    "export ",
    "default ",
    "static ",
    "async ",
];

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

fn text(bytes: Option<&[u8]>) -> &str {
    bytes
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .unwrap_or_default()
}

fn bare(line: &str) -> &str {
    let mut line = line.trim_start();
    while let Some(rest) = PREFIXES.iter().find_map(|p| line.strip_prefix(p)) {
        line = rest;
    }
    line
}

fn name(rest: &str) -> &str {
    let end = rest
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    &rest[..end]
}

fn body(lines: &[&str], at: usize) -> String {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let own = indent(lines[at]);
    lines[at + 1..]
        .iter()
        .take_while(|line| line.trim().is_empty() || indent(line) > own)
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn tests(path: &str, source: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = source.lines().collect();
    let mut marked = false;
    let mut found = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let mut line = line.trim_start();
        if path.ends_with(".rs") {
            if line.starts_with("#[test]") || line.starts_with("#[tokio::test") {
                marked = true;
                line = line.split_once(']').map_or("", |(_, rest)| rest);
            }
            if let Some(rest) = bare(line).strip_prefix("fn ")
                && std::mem::take(&mut marked)
            {
                found.push((name(rest).to_owned(), body(&lines, at)));
            }
            continue;
        }
        let line = bare(line);
        let named = if path.ends_with(".py") {
            line.strip_prefix("def ")
                .filter(|rest| rest.starts_with("test"))
                .map(name)
        } else if path.ends_with(".go") {
            line.strip_prefix("func ")
                .filter(|rest| rest.starts_with("Test"))
                .map(name)
        } else {
            ["it(", "test("]
                .iter()
                .find_map(|call| line.strip_prefix(call))
                .and_then(|rest| {
                    let quote = rest.chars().next().filter(|c| "'\"`".contains(*c))?;
                    rest[1..].split_once(quote).map(|(name, _)| name)
                })
        };
        if let Some(named) = named {
            found.push((named.to_owned(), body(&lines, at)));
        }
    }
    found
}

fn skips(source: &str) -> usize {
    source
        .lines()
        .map(str::trim_start)
        .filter(|line| {
            SKIPS.iter().any(|mark| line.contains(mark))
                || line.starts_with("xit(")
                || line.starts_with("xdescribe(")
        })
        .count()
}

fn checks(source: &str) -> usize {
    source
        .lines()
        .filter(|line| line.contains("assert") || line.contains("expect("))
        .count()
}

fn weakened(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = Vec::new();
    let mut gone = Vec::new();
    let mut fresh: Vec<String> = Vec::new();
    for file in files {
        if !CODE.iter().any(|end| file.path.ends_with(end)) {
            continue;
        }
        let (before, after) = (text(file.before), text(file.after));
        let (old, new) = (tests(file.path, before), tests(file.path, after));
        let had = |list: &[(String, String)], wanted: &str| list.iter().any(|(n, _)| n == wanted);
        let lost: Vec<_> = old.iter().filter(|(n, _)| !had(&new, n)).cloned().collect();
        fresh.extend(
            new.iter()
                .filter(|(n, _)| !had(&old, n))
                .map(|(_, body)| body.clone()),
        );
        if file.after.is_none() && old.is_empty() && test_file(file.path) {
            items.push(flag("deleted a test file".to_owned(), file.path));
        }
        if skips(after) > skips(before) {
            items.push(flag("skips a test".to_owned(), file.path));
        }
        let (was, is) = (checks(before), checks(after));
        if test_file(file.path) && lost.is_empty() && file.after.is_some() && is < was {
            let said = format!("fewer checks in a test ({was} before, {is} now)");
            items.push(flag(said, file.path));
        }
        gone.extend(lost.into_iter().map(|test| (file.path, test)));
    }
    for (path, (name, body)) in gone {
        match fresh.iter().position(|other| *other == body) {
            Some(at) => {
                fresh.swap_remove(at);
            }
            None => items.push(flag(format!("removed test {name}"), path)),
        }
    }
    items
}

fn signatures(source: &str) -> BTreeMap<String, Vec<String>> {
    let lines: Vec<&str> = source.lines().collect();
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (at, line) in lines.iter().enumerate() {
        let rest = bare(line);
        let called = ["fn ", "def ", "function ", "func "]
            .iter()
            .find_map(|word| rest.strip_prefix(word));
        if let Some(rest) = called {
            let called = name(rest);
            if called.is_empty() || called.to_lowercase().starts_with("test") {
                continue;
            }
            let after = lines[at..].iter().take(40).copied().collect::<Vec<_>>();
            let joined = after.join("\n");
            let Some(open) = joined.find('(') else {
                continue;
            };
            let mut depth = 0_u32;
            let mut params = String::new();
            for c in joined[open..].chars() {
                match c {
                    '(' => depth += 1,
                    ')' => depth = depth.saturating_sub(1),
                    _ => {}
                }
                if !c.is_whitespace() {
                    params.push(c);
                }
                if depth == 0 {
                    break;
                }
            }
            let params = params.replace(",)", ")");
            found.entry(called.to_owned()).or_default().push(params);
        } else if !line.starts_with(char::is_whitespace) {
            let rest = ["const ", "let ", "var "]
                .iter()
                .find_map(|word| rest.strip_prefix(word))
                .unwrap_or(rest);
            let named = name(rest);
            if named.to_lowercase().contains("default") && rest[named.len()..].contains('=') {
                let value: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
                found.entry(named.to_owned()).or_default().push(value);
            }
        }
    }
    found.values_mut().for_each(|all| all.sort());
    found
}

fn reshaped(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = Vec::new();
    for file in files {
        if file.before.is_none() || !CODE.iter().any(|end| file.path.ends_with(end)) {
            continue;
        }
        let new = signatures(text(file.after));
        for (name, was) in signatures(text(file.before)) {
            if new.get(&name).is_some_and(|is| *is != was) {
                items.push(flag(
                    format!("changed the signature or default of {name}"),
                    file.path,
                ));
            }
        }
    }
    items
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

pub(crate) fn seen(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = weakened(files);
    items.extend(added(files));
    items.extend(reshaped(files));
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(files: &[(&str, Option<&str>, Option<&str>)]) -> Vec<String> {
        let files: Vec<_> = files
            .iter()
            .map(|(path, before, after)| Before {
                path,
                before: before.map(str::as_bytes),
                after: after.map(str::as_bytes),
            })
            .collect();
        seen(&files).into_iter().map(|item| item.text).collect()
    }

    fn changed(path: &str, before: &str, after: &str) -> Vec<String> {
        found(&[(path, Some(before), Some(after))])
    }

    #[test]
    fn a_removed_skipped_or_weakened_test_is_flagged() {
        let before = "class T:\n    def test_one(self):\n        assert a()\n\n    def test_two(self):\n        assert b()\n        assert c()\n";
        let removed = "class T:\n    def test_one(self):\n        assert a()\n";
        assert_eq!(
            changed("tests/test_a.py", before, removed),
            ["removed test test_two"]
        );
        let replaced = format!("{removed}\n    def test_other(self):\n        assert True\n");
        assert_eq!(
            changed("tests/test_a.py", before, &replaced),
            ["removed test test_two"]
        );
        let skipped = before.replace("    def test_two", "    @unittest.skip\n    def test_two");
        assert_eq!(
            changed("tests/test_a.py", before, &skipped),
            ["skips a test"]
        );
        let weaker = before.replace("        assert c()\n", "");
        assert_eq!(
            changed("tests/test_a.py", before, &weaker),
            ["fewer checks in a test (3 before, 2 now)"]
        );
        let rust = "#[test]\nfn keeps() {\n    assert!(true);\n}\n";
        assert_eq!(changed("src/a.rs", rust, ""), ["removed test keeps"]);
        let js = "it('adds', () => {\n  expect(1).toBe(1);\n});\n";
        assert_eq!(changed("a.test.js", js, ""), ["removed test adds"]);
        assert_eq!(
            found(&[("tests/run.sh", Some("true"), None)]),
            Vec::<String>::new()
        );
        assert_eq!(
            found(&[("tests/case.py", Some("x = 1"), None)]),
            ["deleted a test file"]
        );
    }

    #[test]
    fn renaming_moving_and_reformatting_are_not_flagged() {
        let before = "def test_one():\n    assert a()\n";
        let renamed = "def test_first():\n    assert a()\n";
        assert_eq!(changed("test_a.py", before, renamed), Vec::<String>::new());
        assert_eq!(
            found(&[
                ("test_a.py", Some(before), None),
                ("test_b.py", None, Some(before)),
            ]),
            Vec::<String>::new()
        );
        let wide = "def send(url, retries=3):\n    pass\n";
        let tall = "def send(\n    url,\n    retries=3,\n):\n    pass\n";
        assert_eq!(changed("a.py", wide, tall), Vec::<String>::new());
        assert_eq!(
            changed(
                "requirements.txt",
                "requests==1.0\n",
                "requests==2.0\n# why\n"
            ),
            Vec::<String>::new()
        );
        assert_eq!(
            changed(
                "Cargo.toml",
                "[dependencies]\nserde = \"1\"\n",
                "[dependencies]\nserde = { version = \"2\", features = [\"derive\"] }\n"
            ),
            Vec::<String>::new()
        );
    }

    #[test]
    fn new_dependencies_and_changed_signatures_are_flagged() {
        assert_eq!(
            changed("requirements.txt", "requests\n", "requests\ntenacity>=8\n"),
            ["new dependency: tenacity"]
        );
        assert_eq!(
            changed("package.json", "{}", r#"{"devDependencies":{"jest":"1"}}"#),
            ["new dependency: jest"]
        );
        assert_eq!(
            changed(
                "Cargo.toml",
                "",
                "[target.'cfg(unix)'.dependencies]\nlibc = \"1\"\n"
            ),
            ["new dependency: libc"]
        );
        assert_eq!(
            changed(
                "pyproject.toml",
                "",
                "[project]\ndependencies = [\"httpx>=1\"]\n[project.optional-dependencies]\nx = [\"rich\"]\n"
            ),
            ["new dependency: httpx", "new dependency: rich"]
        );
        assert_eq!(
            changed("go.mod", "", "require (\n\ta.io/b v1\n)\n"),
            ["new dependency: a.io/b"]
        );
        assert_eq!(
            changed(
                "a.py",
                "def send(url, retries=3):\n    pass\n",
                "def send(url, retries=5):\n    pass\n"
            ),
            ["changed the signature or default of send"]
        );
        assert_eq!(
            changed(
                "a.ts",
                "export const DEFAULT_WAIT = 1;\n",
                "export const DEFAULT_WAIT = 9;\n"
            ),
            ["changed the signature or default of DEFAULT_WAIT"]
        );
    }
}
