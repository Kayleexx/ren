use super::test_file;
use std::{collections::BTreeSet, path::Path};

const SKIPPED: [&str; 6] = [
    "node_modules",
    "target",
    "venv",
    "dist",
    "build",
    "__pycache__",
];
const DEPTH: usize = 3;
const MOST: usize = 2000;

pub(crate) fn files(root: &Path, drafted: &[(String, Option<Vec<u8>>)]) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let mut folders = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((folder, under, depth)) = folders.pop() {
        let Ok(entries) = std::fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if name.starts_with('.') || names.len() >= MOST {
                continue;
            }
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() {
                names.insert(format!("{under}{name}"));
            } else if kind.is_dir() && depth < DEPTH && !SKIPPED.contains(&name.as_str()) {
                folders.push((entry.path(), format!("{under}{name}/"), depth + 1));
            }
        }
    }
    for (path, content) in drafted {
        match content {
            Some(_) => names.insert(path.clone()),
            None => names.remove(path),
        };
    }
    names
}

fn manifest(read: &impl Fn(&str) -> Option<String>) -> Option<serde_json::Value> {
    serde_json::from_str(&read("package.json")?).ok()
}

fn scripted(package: &serde_json::Value, name: &str) -> Option<String> {
    let script = package.get("scripts")?.get(name)?.as_str()?;
    (!script.contains("no test specified")).then(|| script.to_owned())
}

fn python_tests(names: &BTreeSet<String>) -> Vec<&String> {
    names
        .iter()
        .filter(|name| name.ends_with(".py") && test_file(name))
        .collect()
}

pub(crate) fn test_command(
    names: &BTreeSet<String>,
    read: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let has = |name: &str| names.contains(name);
    if read("Makefile").is_some_and(|make| make.lines().any(|line| line.starts_with("test:"))) {
        return Some("make test".to_owned());
    }
    if manifest(&read).is_some_and(|package| scripted(&package, "test").is_some()) {
        return Some("npm test".to_owned());
    }
    if has("Cargo.toml") {
        return Some("cargo test".to_owned());
    }
    if has("go.mod") {
        return Some("go test ./...".to_owned());
    }
    let python = python_tests(names);
    if !python.is_empty() {
        let pytest = ["pytest.ini", "conftest.py", "tests/conftest.py"]
            .iter()
            .any(|name| has(name))
            || ["pyproject.toml", "setup.cfg", "requirements.txt"]
                .iter()
                .any(|name| read(name).is_some_and(|text| text.contains("pytest")))
            || python
                .iter()
                .any(|name| read(name).is_some_and(|text| text.contains("import pytest")));
        if pytest {
            return Some("python3 -m pytest -q".to_owned());
        }
        let inside = |folder: &str| {
            python.iter().all(|name| name.starts_with(folder))
                && !has(&format!("{folder}__init__.py"))
        };
        let folder = ["tests/", "test/"].into_iter().find(|f| inside(f));
        return Some(match folder {
            Some(folder) => format!(
                "python3 -m unittest discover -s {}",
                &folder[..folder.len() - 1]
            ),
            None => "python3 -m unittest".to_owned(),
        });
    }
    let node = names.iter().any(|name| {
        [".js", ".mjs", ".cjs"]
            .iter()
            .any(|end| name.ends_with(end))
            && test_file(name)
    });
    node.then(|| "node --test".to_owned())
}

fn quoted(path: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_alphanumeric() || "._-/".contains(c);
    (!path.starts_with('-') && path.chars().all(plain)).then(|| path.to_owned())
}

pub(crate) fn start_command(
    changed: &[String],
    names: &BTreeSet<String>,
    read: impl Fn(&str) -> Option<String>,
) -> Option<String> {
    let package = manifest(&read);
    let named: Vec<String> = package
        .iter()
        .flat_map(|package| {
            let started = scripted(package, "start")
                .and_then(|script| script.strip_prefix("node ").map(str::to_owned));
            let main = package.get("main").and_then(|main| main.as_str());
            let bin = package.get("bin").and_then(|bin| {
                bin.as_str()
                    .or_else(|| bin.as_object()?.values().next()?.as_str())
            });
            [started, main.map(str::to_owned), bin.map(str::to_owned)]
        })
        .flatten()
        .map(|path| path.trim_start_matches("./").to_owned())
        .filter(|path| names.contains(path))
        .collect();
    let touched = changed.iter().any(|path| !test_file(path));
    if let Some(path) = named
        .first()
        .filter(|_| touched)
        .and_then(|path| quoted(path))
    {
        return Some(format!("node {path}"));
    }
    changed
        .iter()
        .filter(|path| !test_file(path) && path.ends_with(".py"))
        .filter(|path| {
            path.ends_with("__main__.py")
                || read(path).is_some_and(|text| text.contains("__name__ == \"__main__\""))
                || read(path).is_some_and(|text| text.contains("__name__ == '__main__'"))
        })
        .find_map(|path| quoted(path))
        .map(|path| format!("python3 {path}"))
}

const CRASHES: [&str; 9] = [
    "SyntaxError",
    "ReferenceError",
    "TypeError",
    "ImportError",
    "ModuleNotFoundError",
    "Cannot find module",
    "NameError",
    "AttributeError",
    "Traceback (most recent call last)",
];

pub(crate) fn last_line(output: &str) -> String {
    let line = output.lines().rev().find(|line| !line.trim().is_empty());
    line.unwrap_or("it exits with an error")
        .trim()
        .chars()
        .take(100)
        .collect()
}

pub(crate) fn crashed(code: Option<i32>, output: &str) -> Option<String> {
    if code == Some(0) || code == Some(124) {
        return None;
    }
    CRASHES.iter().find_map(|crash| {
        output
            .lines()
            .rev()
            .find(|line| line.contains(crash))
            .map(|line| line.trim().chars().take(100).collect())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(files: &[(&str, &str)]) -> Option<String> {
        let names = files.iter().map(|(name, _)| (*name).to_owned()).collect();
        test_command(&names, |wanted| {
            files
                .iter()
                .find(|(name, _)| *name == wanted)
                .map(|(_, text)| (*text).to_owned())
        })
    }

    #[test]
    fn the_projects_own_test_command_is_found() {
        let node = r#"{"scripts":{"test":"node --test"}}"#;
        let stub = r#"{"scripts":{"test":"echo \"Error: no test specified\" && exit 1"}}"#;
        for (files, found) in [
            (&[("package.json", node)][..], Some("npm test")),
            (&[("package.json", stub)][..], None),
            (&[("Cargo.toml", "")][..], Some("cargo test")),
            (&[("Makefile", "test:\n\ttrue\n")][..], Some("make test")),
            (
                &[("a.py", ""), ("test_a.py", "")][..],
                Some("python3 -m unittest"),
            ),
            (
                &[("a.py", ""), ("tests/test_a.py", "")][..],
                Some("python3 -m unittest discover -s tests"),
            ),
            (
                &[("test_a.py", "import pytest")][..],
                Some("python3 -m pytest -q"),
            ),
            (&[("a.test.js", "")][..], Some("node --test")),
            (&[("a.py", "")][..], None),
        ] {
            assert_eq!(command(files).as_deref(), found, "{files:?}");
        }
    }

    #[test]
    fn a_crash_is_told_apart_from_asking_for_arguments() {
        assert_eq!(crashed(Some(2), "usage: a.py FILE"), None);
        assert_eq!(crashed(Some(124), "Traceback"), None);
        assert_eq!(
            crashed(
                Some(1),
                "x\nReferenceError: toCents is not defined\n  at main"
            ),
            Some("ReferenceError: toCents is not defined".to_owned())
        );
    }
}
