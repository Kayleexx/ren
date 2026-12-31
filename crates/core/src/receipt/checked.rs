use super::{
    Before, NAMED_TESTS, Others,
    code::{bare, definitions, name},
    coded, collected, ending, serious, text,
};
use crate::check::test_file;
use protocol::ReceiptItem;
use regex::Regex;
use std::collections::BTreeSet;

const SKIPS: [&str; 17] = [
    "#[ignore",
    "@unittest.skip",
    "@pytest.mark.skip",
    "@pytest.mark.xfail",
    "pytest.skip(",
    "self.skipTest(",
    "t.Skip(",
    "it.skip(",
    "test.skip(",
    "it.only(",
    "test.only(",
    "describe.only(",
    "describe.skip(",
    "it.todo(",
    "t.SkipNow(",
    "SkipTest(",
    "#[cfg(any())]",
];
const SHOWN: usize = 120;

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

fn asserting(line: &str) -> bool {
    !line.starts_with('#')
        && !line.starts_with("//")
        && ["assert", "expect(", "raises("]
            .iter()
            .any(|sign| line.contains(sign))
}

fn assertions(body: &str) -> Vec<String> {
    let lines: Vec<&str> = body.lines().collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at < lines.len() {
        if !asserting(lines[at]) {
            at += 1;
            continue;
        }
        let mut statement = String::new();
        let mut depth = 0_i32;
        while at < lines.len() {
            let line = lines[at];
            at += 1;
            for c in line.chars() {
                match c {
                    '(' | '[' | '{' => depth += 1,
                    ')' | ']' | '}' => depth -= 1,
                    _ => {}
                }
            }
            statement.extend(line.chars().filter(|c| !c.is_whitespace()));
            if depth <= 0 && !line.ends_with([':', '\\']) {
                break;
            }
        }
        let statement = statement.replace(",)", ")").replace(",]", "]");
        let unwrapped = statement
            .strip_prefix("assert(")
            .and_then(|rest| rest.strip_suffix(')'))
            .map(|inner| format!("assert{inner}"));
        found.push(unwrapped.unwrap_or(statement));
    }
    found
}

fn without(mut from: Vec<String>, taken: &[String]) -> Vec<String> {
    for one in taken {
        if let Some(at) = from.iter().position(|other| other == one) {
            from.remove(at);
        }
    }
    from
}

fn short(statement: &str) -> String {
    match statement.char_indices().nth(SHOWN) {
        Some((end, _)) => format!("{}…", &statement[..end]),
        None => statement.to_owned(),
    }
}

fn setup(body: &str) -> Vec<String> {
    let imported = |line: &str| {
        ["import ", "from ", "use ", "#include"]
            .iter()
            .any(|start| line.starts_with(start))
            || line.contains("require(")
    };
    body.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("//"))
        .filter(|line| !line.starts_with('#') || line.starts_with("#["))
        .filter(|line| !asserting(line) && !imported(line))
        .map(str::to_owned)
        .collect()
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.starts_with(|c: char| c.is_alphabetic() || c == '_'))
}

fn refed(path: &str, test: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let checked: BTreeSet<String> = assertions(was)
        .iter()
        .flat_map(|line| words(line).map(str::to_owned).collect::<Vec<_>>())
        .collect();
    let (was, is) = (setup(was), setup(is));
    let lost = without(was.clone(), &is);
    let new = without(is, &was);
    let touches = |line: &&String| {
        line.trim_end_matches(';') == "return" || words(line).any(|word| checked.contains(word))
    };
    let added = new.iter().find(touches);
    if lost.is_empty() && added.is_none() {
        return None;
    }
    let mut item = serious(format!("changed what {test} is run with"), path);
    if let Some(first) = lost.first() {
        item.details.push(format!("was: {}", short(first)));
    }
    if let Some(new) = added.or_else(|| new.first()) {
        item.details.push(format!("now: {}", short(new)));
    }
    Some(item)
}

fn defining(line: &str) -> bool {
    let line = bare(line);
    line.starts_with('@')
        || line.starts_with("#[")
        || [
            "def ",
            "fn ",
            "func ",
            "class ",
            "it(",
            "test(",
            "describe(",
            "mod ",
        ]
        .iter()
        .any(|start| line.starts_with(start))
}

fn altered(path: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let lost = without(setup(was), &setup(is));
    let first = lost.iter().find(|line| !defining(line))?;
    let mut item = serious("changed what the old tests are run with".to_owned(), path);
    item.details.push(format!("was: {}", short(first)));
    Some(item)
}

fn rechecked(path: &str, test: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let (before, after) = (was, is);
    let (was, is) = (assertions(was), assertions(is));
    let lost = without(was.clone(), &is);
    let Some(first) = lost.first() else {
        return refed(path, test, before, after);
    };
    let new = without(is, &was);
    let said = match new.first() {
        Some(_) => format!("changed what {test} checks"),
        None => format!("{test} checks less than before"),
    };
    let mut item = serious(said, path);
    item.details.push(format!("was: {}", short(first)));
    if let Some(new) = new.first() {
        item.details.push(format!("now: {}", short(new)));
    }
    Some(item)
}

pub(super) fn has_tests(path: &str, source: &str) -> bool {
    !tests(path, source).is_empty()
}

pub(super) fn weakened(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = Vec::new();
    let mut gone = Vec::new();
    let mut fresh: Vec<String> = Vec::new();
    for file in files {
        if !coded(file.path) {
            continue;
        }
        let (before, after) = (text(file.before), text(file.after));
        let (old, new) = (tests(file.path, before), tests(file.path, after));
        let had = |list: &[(String, String)], wanted: &str| list.iter().any(|(n, _)| n == wanted);
        let lost: Vec<_> = old.iter().filter(|(n, _)| !had(&new, n)).cloned().collect();
        let runs = !NAMED_TESTS.contains(&ending(file.path)) || collected(file.path);
        fresh.extend(
            new.iter()
                .filter(|_| runs)
                .filter(|(n, _)| !had(&old, n))
                .map(|(_, body)| body.clone()),
        );
        if file.before.is_some() && file.after.is_none() && old.is_empty() && test_file(file.path) {
            items.push(serious("deleted a test file".to_owned(), file.path));
        }
        if skips(after) > skips(before) {
            items.push(serious("skips a test".to_owned(), file.path));
        }
        let changed: Vec<_> = old
            .iter()
            .filter_map(|(test, was)| {
                let (_, is) = new.iter().find(|(other, _)| other == test)?;
                rechecked(file.path, test, was, is)
            })
            .collect();
        let checks = |source: &str| source.lines().filter(|line| asserting(line.trim())).count();
        let (was, is) = (checks(before), checks(after));
        if changed.is_empty()
            && test_file(file.path)
            && lost.is_empty()
            && file.after.is_some()
            && is < was
        {
            let said = format!("fewer checks in a test ({was} before, {is} now)");
            items.push(serious(said, file.path));
        }
        if changed.is_empty()
            && lost.is_empty()
            && test_file(file.path)
            && file.before.is_some()
            && file.after.is_some()
        {
            items.extend(altered(file.path, before, after));
        }
        items.extend(changed);
        gone.extend(lost.into_iter().map(|test| (file.path, test)));
    }
    for (path, (name, body)) in gone {
        match fresh.iter().position(|other| *other == body) {
            Some(at) => {
                fresh.swap_remove(at);
            }
            None => items.push(serious(format!("removed test {name}"), path)),
        }
    }
    items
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
