use super::{Before, Others, coded, flag, serious, text};
use crate::check::test_file;
use protocol::ReceiptItem;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};

const HEADERS: [&str; 5] = ["fn ", "def ", "function ", "func ", "class "];
const AGAIN: [&str; 7] = [
    "setter", "deleter", "getter", "property", "overload", "register", "cfg(",
];
const PREFIXES: [&str; 6] = [
    "pub(crate) ",
    "pub ",
    "export ",
    "default ",
    "static ",
    "async ",
];
const PARAMETER_LINES: usize = 40;
const CALLERS: usize = 5;

pub(crate) struct Def {
    pub name: String,
    pub at: usize,
    pub owner: Vec<String>,
    chain: String,
    params: Option<String>,
    again: bool,
}

pub(crate) fn bare(line: &str) -> &str {
    let mut line = line.trim_start();
    while let Some(rest) = PREFIXES.iter().find_map(|p| line.strip_prefix(p)) {
        line = rest;
    }
    line
}

pub(super) fn name(rest: &str) -> &str {
    let end = rest
        .find(|c: char| !c.is_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    &rest[..end]
}

fn header(line: &str) -> Option<(String, bool)> {
    let rest = bare(line);
    if rest.starts_with("impl ") || rest.starts_with("impl<") {
        return Some((rest.trim_end_matches([' ', '{']).to_owned(), false));
    }
    if let Some((word, mut rest)) = HEADERS
        .iter()
        .find_map(|word| Some((*word, rest.strip_prefix(word)?)))
    {
        if word == "func " && rest.starts_with('(') {
            rest = rest.split_once(')')?.1.trim_start();
        }
        let named = name(rest);
        return (!named.is_empty()).then(|| (named.to_owned(), word != "class "));
    }
    let rest = ["const ", "let ", "var "]
        .iter()
        .find_map(|word| rest.strip_prefix(word))?;
    let named = name(rest);
    let value = rest[named.len()..]
        .trim_start()
        .strip_prefix('=')?
        .trim_start();
    let value = value.strip_prefix("async ").unwrap_or(value);
    let called = value.starts_with("function") || (value.starts_with('(') && value.contains("=>"));
    (!named.is_empty() && called).then(|| (named.to_owned(), true))
}

fn parameters(lines: &[&str]) -> Option<String> {
    let open = lines.first()?.find('(')?;
    let joined = lines
        .iter()
        .take(PARAMETER_LINES)
        .copied()
        .collect::<Vec<_>>()
        .join("\n");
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
    Some(params.replace(",)", ")"))
}

pub(crate) fn definitions(source: &str) -> Vec<Def> {
    let lines: Vec<&str> = source.lines().collect();
    let mut stack: Vec<(usize, &str, Option<String>)> = Vec::new();
    let mut found = Vec::new();
    let mut again = false;
    for (at, line) in lines.iter().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('@') || trimmed.starts_with("#[") {
            again |= AGAIN.iter().any(|mark| trimmed.contains(mark));
            continue;
        }
        let skipped = trimmed.is_empty()
            || trimmed.starts_with("//")
            || trimmed.starts_with('#')
            || trimmed.starts_with([')', ']', '}', '{']);
        if skipped {
            continue;
        }
        let indent = line.len() - trimmed.len();
        while stack.last().is_some_and(|above| above.0 >= indent) {
            stack.pop();
        }
        let named = header(trimmed);
        if let Some((named, called)) = &named {
            found.push(Def {
                at,
                name: named.clone(),
                owner: stack.iter().filter_map(|above| above.2.clone()).collect(),
                chain: stack
                    .iter()
                    .map(|above| above.1)
                    .collect::<Vec<_>>()
                    .join("\n"),
                params: called.then(|| parameters(&lines[at..])).flatten(),
                again: again || trimmed.trim_end().ends_with(';'),
            });
        }
        stack.push((indent, trimmed, named.map(|(named, _)| named)));
        again = false;
    }
    found
}

pub(crate) fn has(list: &[Def], wanted: &Def) -> bool {
    list.iter()
        .any(|def| def.name == wanted.name && def.owner == wanted.owner)
}

fn stem(path: &str) -> &str {
    let file = path.rsplit('/').next().unwrap_or(path);
    file.split('.').next().unwrap_or(file)
}

pub(crate) fn brought_in(source: &str, named: &str) -> bool {
    let named = regex::escape(named);
    let pattern = format!(
        r"(?m)^[ \t]*(?:from[ \t]+[^ \t]+[ \t]+)?(?:import|use)[ \t][^\n]*(?-u:\b){named}(?-u:\b)|^{named}[ \t]*="
    );
    Regex::new(&pattern).is_ok_and(|found| found.is_match(source))
}

struct Uses {
    plain: Regex,
    qualified: Regex,
    stem: Regex,
}

fn uses(path: &str, gone: &Def) -> Option<Uses> {
    let named = regex::escape(&gone.name);
    let stem = regex::escape(stem(path));
    let (plain, qualified) = match gone.owner.last() {
        None => (
            format!(r"(?:^|[^.A-Za-z0-9_]){named}[ \t]*\("),
            format!(r"(?-u:\b){stem}(?:\.|::){named}(?-u:\b)"),
        ),
        Some(class) => {
            let class = regex::escape(class);
            (
                format!(r"(?-u:\b)(?:self|this|Self|cls)(?:\.|::){named}(?-u:\b)"),
                format!(r"(?-u:\b){class}(?:\.|::){named}(?-u:\b)"),
            )
        }
    };
    Some(Uses {
        plain: Regex::new(&plain).ok()?,
        qualified: Regex::new(&qualified).ok()?,
        stem: Regex::new(&format!(r"(?-u:\b){stem}(?-u:\b)")).ok()?,
    })
}

fn still_used(uses: &Uses, gone: &Def, own: bool, source: &str) -> bool {
    let live = |line: &&str| {
        let line = line.trim_start();
        !line.starts_with('#')
            && !line.starts_with("//")
            && header(line).is_none_or(|(named, _)| named != gone.name)
    };
    let defines = definitions(source)
        .iter()
        .any(|def| def.name == gone.name && def.owner == gone.owner);
    if source
        .lines()
        .filter(live)
        .any(|line| uses.qualified.is_match(line))
    {
        return true;
    }
    let member = !gone.owner.is_empty();
    let reaches = own || (!member && !defines && uses.stem.is_match(source));
    reaches
        && source
            .lines()
            .filter(live)
            .any(|line| uses.plain.is_match(line))
}

pub(super) fn removed(files: &[Before<'_>], others: &Others<'_>) -> Vec<ReceiptItem> {
    let mut gone = Vec::new();
    for file in files {
        if file.before.is_none() || !coded(file.path) || test_file(file.path) {
            continue;
        }
        let (before, after) = (text(file.before), text(file.after));
        let new = definitions(after);
        for def in definitions(before) {
            if has(&new, &def) || def.name.starts_with("__") || def.name.starts_with("test") {
                continue;
            }
            let moved = files.iter().any(|other| {
                other.path != file.path
                    && has(&definitions(text(other.after)), &def)
                    && !has(&definitions(text(other.before)), &def)
            });
            if !moved && !brought_in(after, &def.name) {
                gone.push((file.path, def));
            }
        }
    }
    let mut items = Vec::new();
    for (path, def) in gone {
        let Some(uses) = uses(path, &def) else {
            continue;
        };
        let changed = files.iter().map(|file| (file.path, text(file.after)));
        let kept = others
            .iter()
            .filter(|(other, _)| !files.iter().any(|file| file.path == other))
            .map(|(other, source)| (other.as_str(), source.as_str()));
        let users: BTreeSet<&str> = changed
            .chain(kept)
            .filter(|(user, source)| coded(user) && still_used(&uses, &def, *user == path, source))
            .map(|(user, _)| user)
            .collect();
        if users.is_empty() {
            continue;
        }
        let users: Vec<&str> = users.into_iter().take(CALLERS).collect();
        let mut item = serious(format!("removed {}, which is still called", def.name), path);
        item.details.push(format!("used in {}", users.join(", ")));
        items.push(item);
    }
    items
}

pub(super) fn duplicated(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let counted = |source: &str| {
        let mut count: BTreeMap<(String, String), usize> = BTreeMap::new();
        for def in definitions(source).into_iter().filter(|def| !def.again) {
            *count.entry((def.chain, def.name)).or_default() += 1;
        }
        count
    };
    let mut items = Vec::new();
    for file in files {
        if !coded(file.path) || file.path.ends_with(".java") {
            continue;
        }
        let before = counted(text(file.before));
        for (key, now) in counted(text(file.after)) {
            if now > 1 && now > before.get(&key).copied().unwrap_or_default() {
                let said = format!("defines {} twice; the later one wins", key.1);
                items.push(serious(said, file.path));
            }
        }
    }
    items
}

fn signatures(source: &str) -> BTreeMap<(Vec<String>, String), BTreeSet<String>> {
    let mut found: BTreeMap<(Vec<String>, String), BTreeSet<String>> = BTreeMap::new();
    for def in definitions(source) {
        if let Some(params) = def.params
            && !def.name.to_lowercase().starts_with("test")
        {
            found
                .entry((def.owner, def.name))
                .or_default()
                .insert(params);
        }
    }
    for line in source.lines() {
        if line.starts_with(char::is_whitespace) || header(line).is_some() {
            continue;
        }
        let rest = bare(line);
        let rest = ["const ", "let ", "var "]
            .iter()
            .find_map(|word| rest.strip_prefix(word))
            .unwrap_or(rest);
        let named = name(rest);
        if named.to_lowercase().contains("default") && rest[named.len()..].contains('=') {
            let value: String = rest.chars().filter(|c| !c.is_whitespace()).collect();
            found
                .entry((Vec::new(), named.to_owned()))
                .or_default()
                .insert(value);
        }
    }
    found
}

pub(super) fn reshaped(files: &[Before<'_>]) -> Vec<ReceiptItem> {
    let mut items = Vec::new();
    for file in files {
        if file.before.is_none() || !coded(file.path) {
            continue;
        }
        let new = signatures(text(file.after));
        for (key, was) in signatures(text(file.before)) {
            if new.get(&key).is_some_and(|is| !was.is_subset(is)) {
                let said = format!("changed the signature or default of {}", key.1);
                items.push(flag(said, file.path));
            }
        }
    }
    items
}
