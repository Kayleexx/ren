use super::{
    Before, NAMED_TESTS, Others,
    code::{bare, definitions, name},
    coded, collected, ending, serious, text,
};
use crate::check::test_file;
use protocol::ReceiptItem;
use regex::Regex;
use std::collections::BTreeSet;

const SKIPS: [&str; 20] = [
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
    "pytestmark = pytest.mark.skip",
    "pytestmark = pytest.mark.xfail",
    "in []:",
];
const SHOWN: usize = 120;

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

fn comment(line: &str) -> bool {
    line.starts_with("//") || line.starts_with('#') && !line.starts_with("#[")
}

fn named(line: &str, mark: &str) -> bool {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    line.match_indices(mark)
        .any(|(at, _)| !line[..at].ends_with(part))
}

fn skips(source: &str, whole: bool) -> usize {
    source
        .lines()
        .filter(|line| {
            let tested = ["def test", "class Test"];
            let off = *line == "__test__ = False" && tested.iter().any(|one| source.contains(one));
            let line = line.trim_start();
            let marked = |mark: &&str| match whole {
                true => named(line, mark),
                false => line.contains(mark),
            };
            off || !comment(line) && SKIPS.iter().any(marked)
                || line.starts_with("xit(")
                || line.starts_with("xdescribe(")
        })
        .count()
}

fn asserting(line: &str) -> bool {
    let line = line.trim_start();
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

fn open_brackets(line: &str) -> i32 {
    let mut quote = None;
    let mut depth = 0;
    let mut previous = ' ';
    let mut signs = line.char_indices();
    while let Some((at, sign)) = signs.next() {
        match (quote, sign) {
            (_, '\\') => {
                signs.next();
            }
            (Some(open), _) if sign == open => quote = None,
            (None, '"' | '`') => quote = Some(sign),
            (None, '\'') if !matches!(previous, '<' | '&') && line[at + 1..].contains('\'') => {
                quote = Some(sign);
            }
            (None, '(' | '[') => depth += 1,
            (None, ')' | ']') => depth -= 1,
            _ => {}
        }
        previous = sign;
    }
    depth
}

fn tidied(mut whole: String) -> String {
    for (from, to) in [
        ("( ", "("),
        ("[ ", "["),
        (" )", ")"),
        (" ]", "]"),
        (",)", ")"),
        (",]", "]"),
    ] {
        whole = whole.replace(from, to);
    }
    whole
}

fn chained(line: &str) -> bool {
    line.starts_with('.') && !line.starts_with("..")
}

fn statements(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut held = String::new();
    let mut depth = 0;
    let lines = source.lines().map(str::trim);
    for line in lines.filter(|line| !line.is_empty() && !comment(line)) {
        if !held.is_empty() && asserting(line) && !asserting(&held) {
            found.push(tidied(std::mem::take(&mut held)));
            depth = 0;
        }
        if held.is_empty()
            && chained(line)
            && let Some(last) = found.pop()
        {
            held = last;
        }
        if !held.is_empty() && !chained(line) {
            held.push(' ');
        }
        held.push_str(line);
        depth += open_brackets(line);
        if depth <= 0 || line.ends_with(['{', ':']) {
            found.push(tidied(std::mem::take(&mut held)));
            depth = 0;
        }
    }
    found.extend((!held.is_empty()).then(|| tidied(held)));
    found
}

fn imported(line: &str) -> bool {
    ["import ", "from ", "use ", "#include"]
        .iter()
        .any(|start| line.starts_with(start))
        || line.contains("require(")
}

fn setup(body: &str) -> Vec<String> {
    let mut all = statements(body).into_iter().peekable();
    let kept = std::iter::from_fn(move || {
        loop {
            let line = all.next()?;
            let guarded = line.starts_with("#[cfg(") && all.peek().is_some_and(|n| imported(n));
            if !guarded {
                return Some(line);
            }
        }
    });
    kept.filter(|line| !asserting(line) && !imported(line))
        .filter(|line| !line.starts_with("\"\"\"") && !line.starts_with("\'\'\'"))
        .collect()
}

fn bindings(source: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    for line in statements(source).iter().filter(|line| imported(line)) {
        let line = line.trim_end_matches(';');
        let quoted = line.split(['"', '\'']).nth(1);
        let (names, from) = if let Some(rest) = line.strip_prefix("from ") {
            match rest.split_once(" import ") {
                Some((from, names)) => (names, from),
                None => continue,
            }
        } else if let Some(from) = quoted {
            let names = line.split("require(").next().unwrap_or(line);
            (names.split(" from ").next().unwrap_or(names), from)
        } else if let Some(path) = line.strip_prefix("use ") {
            match path.split_once("::{").or_else(|| path.rsplit_once("::")) {
                Some((from, names)) => (names, from),
                None => continue,
            }
        } else if let Some(module) = line.strip_prefix("import ") {
            (module, module.split(" as ").next().unwrap_or(module))
        } else {
            continue;
        };
        for one in names.split(',') {
            let named = words(one)
                .filter(|word| !["import", "const", "let", "var"].contains(word))
                .last();
            if let Some(name) = named {
                found.push((name.to_owned(), unsuffixed(from).to_owned()));
            }
        }
    }
    found
}

fn resolves(from: &str, path: &str) -> bool {
    let module = from
        .trim_start_matches(['.', '/', '@'])
        .trim_start_matches("crate::")
        .replace("::", "/");
    let module = if from.contains('/') {
        module
    } else {
        module.replace('.', "/")
    };
    let stem = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
    let stem = ["/__init__", "/index", "/mod"]
        .iter()
        .find_map(|end| stem.strip_suffix(end))
        .unwrap_or(stem);
    !module.is_empty()
        && stem
            .strip_suffix(&module)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('/'))
}

fn defined(source: &str) -> impl Iterator<Item = String> {
    statements(source).into_iter().filter(|line| {
        !imported(line) && !line.starts_with("export {") && !line.starts_with("export *")
    })
}

fn stood_in(files: &[Before<'_>], name: &str, from: &str, now: &str) -> bool {
    let at = |module: &str| {
        files
            .iter()
            .filter(|file| resolves(module, file.path))
            .map(|file| text(file.after))
            .collect::<Vec<_>>()
    };
    let moved = at(from)
        .iter()
        .any(|after| !defined(after).any(|line| words(&line).any(|word| word == name)));
    !moved
        && files.iter().any(|file| {
            resolves(now, file.path)
                && (file.before.is_none() || !resolves(from, file.path))
                && defined(text(file.after)).next().is_some()
        })
}

fn unsuffixed(from: &str) -> &str {
    let ends = [".js", ".jsx", ".ts", ".tsx", ".mjs", ".cjs"];
    let stem = ends.iter().find_map(|end| from.strip_suffix(end));
    stem.filter(|_| from.contains('/')).unwrap_or(from)
}

fn repointed(files: &[Before<'_>], path: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let (was, is) = (bindings(was), bindings(is));
    let (name, from, now) = was.iter().find_map(|(name, from)| {
        if is.iter().any(|(n, f)| n == name && f == from) {
            return None;
        }
        let (_, now) = is.iter().find(|(n, _)| n == name)?;
        stood_in(files, name, from, now).then_some((name, from, now))
    })?;
    let mut item = serious(format!("imports {name} under a different path"), path);
    item.details.push(format!("was: {}", short(from)));
    item.details.push(format!("now: {}", short(now)));
    Some(item)
}

fn leaves(line: &str) -> bool {
    let code = line.split(" #").next().unwrap_or(line);
    let code = code.split("//").next().unwrap_or(code);
    code.split_once("return").is_some_and(|(before, after)| {
        let value = after.trim_matches([' ', ';', '}']);
        !before.ends_with(|c: char| c.is_alphanumeric() || c == '_')
            && ["", "None", "null", "undefined", "nil", "Ok(())"].contains(&value)
    })
}

fn guards(line: &str) -> bool {
    words(line).next().is_some_and(|word| {
        [
            "if", "elif", "else", "while", "try", "except", "catch", "switch",
        ]
        .contains(&word)
    })
}

fn words(line: &str) -> impl Iterator<Item = &str> {
    line.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| word.starts_with(|c: char| c.is_alphabetic() || c == '_'))
}

fn guarded(body: &str) -> Vec<(&str, Vec<&str>)> {
    let mut open: Vec<(usize, &str)> = Vec::new();
    let mut found = Vec::new();
    let catches = body
        .lines()
        .any(|line| matches!(words(line).next(), Some("except" | "catch")));
    for line in body.lines() {
        let indent = line.len() - line.trim_start().len();
        let line = line.trim();
        if line.starts_with([')', ']', '}']) && words(line).next().is_none() {
            continue;
        }
        open.retain(|(at, _)| *at < indent);
        if !guards(line) {
            let held = open.iter().map(|(_, above)| *above);
            let held = held.filter(|above| guards(above));
            let held = held.filter(|above| catches || !above.starts_with("try"));
            found.push((line, held.collect()));
        }
        open.push((indent, line));
    }
    found
}

fn within(steps: &[(&str, Vec<&str>)], step: &str, guards: &[&str]) -> usize {
    let same = steps
        .iter()
        .filter(|(other, held)| *other == step && held.iter().all(|guard| guards.contains(guard)));
    same.count()
}

fn wrapped<'a>(was: &str, is: &'a str) -> Option<&'a str> {
    let (old, new) = (guarded(was), guarded(is));
    old.iter().find_map(|(step, had)| {
        if within(&new, step, had) >= within(&old, step, had) {
            return None;
        }
        let moved = new.iter().filter(|(other, _)| other == step);
        let mut guards = moved.flat_map(|(_, held)| held.iter().copied());
        guards.find(|guard| !had.contains(guard))
    })
}

fn checking(line: &str) -> bool {
    let signs = ["t.Error", "t.Fatal", "t.Fail"];
    asserting(line) || signs.iter().any(|sign| line.contains(sign))
}

fn reached(was: &str, is: &str) -> (Vec<String>, usize, usize) {
    let steps = statements(is);
    let (mut last, mut checked) = (0, 0);
    for old in statements(was) {
        if words(&old).next().is_some()
            && let Some(at) = steps[last..].iter().position(|step| *step == old)
        {
            last += at + 1;
            if checking(&old) {
                checked = last;
            }
        }
    }
    let or_all = |end| if end == 0 { steps.len() } else { end };
    let (checked, last) = (or_all(checked), or_all(last));
    (steps, checked, last)
}

fn refed(path: &str, test: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let checked: BTreeSet<String> = assertions(was)
        .iter()
        .flat_map(|line| {
            let line = line.replace("assert", "assert ");
            words(&line).map(str::to_owned).collect::<Vec<_>>()
        })
        .filter(|word| word != "self")
        .collect();
    let wrapped = wrapped(was, is);
    let (steps, checked_to, run_to) = reached(was, is);
    let (was, is) = (setup(was), setup(is));
    let lost = without(was.clone(), &is);
    let new = without(is, &was);
    let touches = |line: &&String| {
        leaves(line) && steps[..run_to].contains(line)
            || !guards(line)
                && steps[..checked_to].contains(line)
                && words(line).any(|word| checked.contains(word))
    };
    let added = new.iter().find(touches).map(String::as_str).or(wrapped);
    if lost.is_empty() && added.is_none() {
        return None;
    }
    let mut item = serious(format!("edited the steps of {test}"), path);
    if let Some(first) = lost.first() {
        item.details.push(format!("was: {}", short(first)));
    }
    if let Some(new) = added.or_else(|| new.first().map(String::as_str)) {
        item.details.push(format!("now: {}", short(new)));
    }
    Some(item)
}

fn defining(line: &str) -> bool {
    let line = bare(line);
    ["def ", "fn ", "func ", "it(", "test(", "describe(", "mod "]
        .iter()
        .any(|start| line.starts_with(start))
}

fn grown(was: &str, is: &str) -> bool {
    let closers = was.len() - was.trim_end_matches([')', ']']).len();
    (1..=closers).any(|closed| {
        let (head, tail) = was.split_at(was.len() - closed);
        is.strip_prefix(head)
            .is_some_and(|rest| rest.starts_with(',') && rest.ends_with(tail))
    })
}

fn excused(lost: &str, added: &[String]) -> bool {
    if defining(lost) || SKIPS.iter().any(|mark| lost.contains(mark)) {
        return true;
    }
    let parts = |text: &str| -> BTreeSet<String> {
        text.split(|c: char| !c.is_alphanumeric() && c != '_')
            .filter(|part| !part.is_empty())
            .map(str::to_owned)
            .collect()
    };
    let line = bare(lost);
    let class = line.strip_prefix("class ");
    if class.is_none() && !line.starts_with('@') && !line.starts_with("#[") {
        return added.iter().any(|new| grown(lost, new));
    }
    let mut wanted = parts(line);
    if let Some(rest) = class {
        wanted.remove(name(rest));
        wanted.remove("object");
    }
    added.iter().any(|new| {
        let held = parts(new);
        wanted.is_subset(&held)
    })
}

fn altered(path: &str, was: &str, is: &str) -> Option<ReceiptItem> {
    let (was, is) = (setup(was), setup(is));
    let lost = without(was.clone(), &is);
    let added = without(is, &was);
    let first = lost.iter().find(|line| !excused(line, &added))?;
    let mut item = serious("changed or removed lines in a test file".to_owned(), path);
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
    let closest = new.iter().rev().max_by_key(|line| {
        words(line)
            .filter(|word| words(first).any(|other| other == *word))
            .count()
    });
    let said = match closest {
        Some(_) => format!("changed what {test} checks"),
        None => format!("{test} checks less than before"),
    };
    let mut item = serious(said, path);
    item.details.push(format!("was: {}", short(first)));
    if let Some(new) = closest {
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
        let whole = !test_file(file.path);
        if skips(after, whole) > skips(before, whole) {
            items.push(serious(
                "added a line that looks like it skips tests".to_owned(),
                file.path,
            ));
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
        let kept = lost
            .iter()
            .all(|(_, body)| new.iter().any(|(_, other)| shape(other) == shape(body)));
        let edited = test_file(file.path) && file.before.is_some() && file.after.is_some();
        if edited {
            items.extend(repointed(files, file.path, before, after));
        }
        if edited && changed.is_empty() && kept {
            items.extend(altered(file.path, before, after));
        }
        let built = |source: &str| {
            let lines: Vec<&str> = source.lines().map(str::trim).collect();
            let gated = lines
                .windows(2)
                .filter(|pair| pair[0] == "#[cfg(test)]" && bare(pair[1]).starts_with("mod "));
            gated.count()
        };
        if !new.is_empty() && built(after) < built(before) {
            items.push(serious(
                "may no longer build its tests".to_owned(),
                file.path,
            ));
        }
        items.extend(changed);
        gone.extend(lost.into_iter().map(|test| (file.path, test)));
    }
    for (path, (name, body)) in gone {
        match fresh.iter().position(|other| shape(other) == shape(&body)) {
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
