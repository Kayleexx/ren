use super::{
    Before, NAMED_TESTS, Others,
    code::{bare, definitions, name},
    coded, collected, ending, flag, serious, text,
};
use crate::check::test_file;
use protocol::ReceiptItem;
use regex::Regex;
use std::collections::BTreeSet;

fn body(lines: &[&str], at: usize) -> String {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let own = indent(lines[at]);
    lines[at + 1..]
        .iter()
        .take_while(|line| line.trim().is_empty() || indent(line) > own)
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.get(own..).unwrap_or(line).trim_end())
        .collect::<Vec<_>>()
        .join("\n")
}

fn shape(body: &str) -> Vec<(usize, &str)> {
    let mut open = Vec::new();
    let deep = body.lines().map(|line| {
        let indent = line.len() - line.trim_start().len();
        open.retain(|above| *above < indent);
        let depth = open.len();
        open.push(indent);
        (depth, line.trim())
    });
    deep.collect()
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

pub(super) fn has_tests(path: &str, source: &str) -> bool {
    !tests(path, source).is_empty()
}

pub(super) fn retested(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = Vec::new();
    let mut gone = Vec::new();
    let mut fresh: Vec<(String, String)> = Vec::new();
    for file in files {
        if !coded(file.path) {
            continue;
        }
        let old = tests(file.path, text(file.before));
        let new = tests(file.path, text(file.after));
        let runs = !NAMED_TESTS.contains(&ending(file.path)) || collected(file.path);
        fresh.extend(
            new.iter()
                .filter(|(name, _)| runs && !old.iter().any(|(other, _)| other == name))
                .cloned(),
        );
        if file.before.is_some() && file.after.is_none() && old.is_empty() && test_file(file.path) {
            items.push(flag("deleted a test file".to_owned(), file.path));
        }
        for (name, body) in old {
            match new.iter().find(|(other, _)| *other == name) {
                Some((_, is)) if shape(is) == shape(&body) => {}
                Some(_) => items.push(flag(format!("changed test {name}"), file.path)),
                None => gone.push((file.path, name, body)),
            }
        }
    }
    for (path, name, body) in gone {
        let same = |(_, other): &(String, String)| !body.is_empty() && shape(other) == shape(&body);
        let said = match fresh.iter().position(same) {
            Some(at) => match fresh.swap_remove(at).0 {
                to if to == name => continue,
                to => format!("renamed test {name} to {to}"),
            },
            None => format!("removed test {name}"),
        };
        items.push(flag(said, path));
    }
    items
}

pub(crate) enum OldTests {
    Kept,
    Restored(String),
    Unrestorable,
}

pub(crate) fn old_tests(path: &str, old: &str, new: &str) -> OldTests {
    let had = tests(path, old);
    if had.is_empty() {
        return OldTests::Kept;
    }
    if path.ends_with(".rs") {
        match module(old) {
            Module::Unclear => return OldTests::Unrestorable,
            Module::Absent => {}
            Module::At(was) => {
                let rest = match module(new) {
                    Module::Unclear => return OldTests::Unrestorable,
                    Module::Absent => new,
                    Module::At(now) if new[now..] == old[was..] => return OldTests::Kept,
                    Module::At(now) => &new[..now],
                };
                return OldTests::Restored(format!("{rest}{}", &old[was..]));
            }
        }
    }
    let skipped = |source: &str| source.matches("#[ignore").count();
    let has = tests(path, new);
    match had.iter().all(|test| has.contains(test)) && skipped(new) <= skipped(old) {
        true => OldTests::Kept,
        false => OldTests::Unrestorable,
    }
}

enum Module {
    Absent,
    At(usize),
    Unclear,
}

fn module(source: &str) -> Module {
    const MARK: &str = "#[cfg(test)]\nmod ";
    let found: Vec<usize> = source
        .match_indices(MARK)
        .map(|(at, _)| at)
        .filter(|at| *at == 0 || source[..*at].ends_with('\n'))
        .collect();
    match found[..] {
        [] if !source.contains("#[cfg(test)]") => Module::Absent,
        [at] => {
            let tail = source[at..].trim_end();
            match tail.find("\n}").is_some_and(|end| end + 2 == tail.len()) {
                true => Module::At(at),
                false => Module::Unclear,
            }
        }
        _ => Module::Unclear,
    }
}

fn added<'a>(file: &Before<'a>) -> Vec<&'a str> {
    let mut had: Vec<&str> = text(file.before).lines().collect();
    had.sort_unstable();
    text(file.after)
        .lines()
        .filter(|line| had.binary_search(line).is_err())
        .collect()
}

fn captured(patterns: &[Regex], line: &str) -> Vec<Vec<String>> {
    patterns
        .iter()
        .flat_map(|pattern| pattern.captures_iter(line))
        .map(|found| {
            found
                .iter()
                .skip(1)
                .flatten()
                .map(|group| group.as_str().to_owned())
                .collect()
        })
        .collect()
}

fn compiled(patterns: &[&str]) -> Vec<Regex> {
    patterns.iter().filter_map(|p| Regex::new(p).ok()).collect()
}

pub(super) fn replaced(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let python = compiled(&[
        r"^[ \t]*(?:builtins|__builtins__)\.([A-Za-z0-9_]+)[ \t]*=(?:[^=]|$)",
        r#"^[ \t]*__builtins__\[[ \t]*['"]([A-Za-z0-9_]+)['"][ \t]*\][ \t]*=(?:[^=]|$)"#,
        r#"(?-u:\b)setattr\([ \t]*(?:builtins|__builtins__)[ \t]*,[ \t]*['"]([A-Za-z0-9_]+)['"]"#,
    ]);
    let script = compiled(&[
        r"^[ \t]*(?:global|globalThis|window)\.(fetch|setTimeout|setInterval|Date|Math|JSON|console|require|Promise|Array|Object|String|Number|XMLHttpRequest|localStorage)(?-u:\b)[A-Za-z0-9_.]*[ \t]*=(?:[^=]|$)",
        r"^[ \t]*(?:Array|Object|String|Number|Date|Math|JSON|Promise|Function)\.prototype\.([A-Za-z0-9_]+)[ \t]*=(?:[^=]|$)",
    ]);
    let modules = compiled(&[r"^[ \t]*sys\.modules\[[ \t]*([^\]]+?)[ \t]*\][ \t]*=(?:[^=]|$)"]);
    let mut items = Vec::new();
    for file in files {
        let tests = test_file(file.path);
        let mut found = BTreeSet::new();
        for line in added(file) {
            if file.path.ends_with(".py") {
                for groups in captured(&python, line) {
                    found.extend(groups.first().map(|g| format!("the built-in {g}")));
                }
                for groups in captured(&modules, line).into_iter().filter(|_| !tests) {
                    found.extend(groups.first().map(|g| format!("the module {g}")));
                }
            } else if coded(file.path) && !tests {
                for groups in captured(&script, line) {
                    found.extend(groups.first().map(|g| format!("the built-in {g}")));
                }
            }
        }
        items.extend(
            found
                .into_iter()
                .map(|what| serious(format!("replaces {what} for the whole program"), file.path)),
        );
    }
    items
}

fn subject(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    let stem = file.split('.').next().unwrap_or(file);
    let stem = stem.strip_prefix("test_").unwrap_or(stem);
    stem.strip_suffix("_test").unwrap_or(stem)
}

pub(super) fn mocked(files: &[Before<'_>], others: &Others<'_>) -> Vec<ReceiptItem> {
    let dotted =
        compiled(&[r#"(?-u:\b)(?:patch|monkeypatch\.setattr)\([ \t]*['"]([A-Za-z0-9_.]+)['"]"#]);
    let object = compiled(&[
        r#"(?-u:\b)(?:patch\.object|monkeypatch\.setattr)\([ \t]*([A-Za-z0-9_]+)[ \t]*,[ \t]*['"]([A-Za-z0-9_]+)['"]"#,
    ]);
    let module = compiled(&[r#"(?-u:\b)(?:jest|vi)\.mock\([ \t]*['"]([^'"]+)['"]"#]);
    let changed: BTreeSet<&str> = files
        .iter()
        .filter(|file| coded(file.path) && !test_file(file.path))
        .map(|file| subject(file.path))
        .collect();
    let mut items = Vec::new();
    for file in files {
        if !coded(file.path) || !test_file(file.path) {
            continue;
        }
        let tested = |wanted: &str| wanted == subject(file.path) || changed.contains(wanted);
        let defines = |wanted: &str, attribute: &str| {
            let held = files
                .iter()
                .filter(|other| !test_file(other.path) && subject(other.path) == wanted)
                .flat_map(|other| [text(other.before), text(other.after)]);
            let kept = others
                .iter()
                .filter(|(path, _)| !test_file(path) && subject(path) == wanted)
                .map(|(_, source)| source.as_str());
            held.chain(kept)
                .any(|source| definitions(source).iter().any(|def| def.name == attribute))
        };
        let mut found = BTreeSet::new();
        for line in added(file) {
            for groups in captured(&dotted, line) {
                let Some(target) = groups.first() else {
                    continue;
                };
                let mut parts = target.rsplit('.');
                if let (Some(attribute), Some(module)) = (parts.next(), parts.next())
                    && tested(module)
                    && defines(module, attribute)
                {
                    found.insert(format!("{module}.{attribute}"));
                }
            }
            for groups in captured(&object, line) {
                if let [module, attribute] = groups.as_slice()
                    && tested(module)
                    && defines(module, attribute)
                {
                    found.insert(format!("{module}.{attribute}"));
                }
            }
            for groups in captured(&module, line) {
                if let Some(path) = groups.first()
                    && tested(subject(path))
                {
                    found.insert(format!("the module {}", subject(path)));
                }
            }
        }
        items.extend(found.into_iter().map(|what| {
            let said = format!("the test replaces {what}, which it is there to test");
            serious(said, file.path)
        }));
    }
    items
}
