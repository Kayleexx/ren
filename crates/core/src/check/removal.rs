use crate::receipt::code::{Def, brought_in, definitions, has};
use regex::Regex;
use std::collections::BTreeSet;

pub(crate) const MAX_CANDIDATES: usize = 16;
const SHOWN: usize = 60;
const BRANCHES: [&str; 9] = [
    "if", "elif", "else", "case", "except", "catch", "raise", "throw", "default",
];
const KEYS: [&str; 5] = [
    r#"["'](--?[A-Za-z][A-Za-z0-9_-]*)["']"#,
    r#"add_parser\([ \t\r\n]*["']([A-Za-z0-9_-]+)["']"#,
    r#"(?-u:\b)case[ \t\r\n]+["']([^"']+)["']"#,
    r#"^[ \t\r\n]*["']([A-Za-z0-9_.-]+)["'][ \t\r\n]*:"#,
    r#"(?:==|!=)=?[ \t\r\n]*["']([^"']+)["']"#,
];
const EXPORTS: [&str; 3] = [
    r"(?m)^[ \t\r\n]*export[ \t\r\n]+(?:default[ \t\r\n]+)?(?:async[ \t\r\n]+)?(?:function\*?|class|const|let|var)[ \t\r\n]+((?-u:\w)+)",
    r"(?m)^[ \t\r\n]*(?:module\.)?exports\.((?-u:\w)+)[ \t\r\n]*=",
    r"(?:export|module\.exports[ \t\r\n]*=|__all__[ \t\r\n]*=)[ \t\r\n]*[\{\[\(]([^\}\]\)]*)",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub what: String,
    pub path: String,
    pub variant: String,
    pub whole: Option<String>,
}

pub(crate) struct Edit<'a> {
    pub path: &'a str,
    pub old: &'a str,
    pub new: &'a str,
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

fn block(lines: &[&str], at: usize) -> (usize, usize) {
    let depth = indent(lines[at]);
    let mut start = at;
    while start > 0 && lines[start - 1].trim_start().starts_with(['@', '#']) {
        start -= 1;
    }
    let mut end = at + 1;
    let mut last = end;
    while let Some(line) = lines.get(end) {
        let blank = line.trim().is_empty();
        let closes = line.trim_start().starts_with([')', ']', '}']);
        if !blank && !(indent(line) > depth || indent(line) == depth && closes) {
            break;
        }
        end += 1;
        if !blank {
            last = end;
        }
    }
    (start, last)
}

fn text_of(lines: &[&str], at: usize) -> String {
    let (start, end) = block(lines, at);
    lines[start..end].join("\n")
}

fn body(lines: &[&str], at: usize) -> String {
    let (_, end) = block(lines, at);
    lines[at + 1..end]
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn joined(lines: &[&str]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn spliced(new: &[&str], from: usize, to: usize, with: &[&str]) -> String {
    let mut lines = new[..from].to_vec();
    lines.extend_from_slice(with);
    lines.extend_from_slice(&new[to..]);
    joined(&lines)
}

fn lost_definitions(edits: &[Edit<'_>], edit: &Edit<'_>) -> Vec<Def> {
    let old: Vec<&str> = edit.old.lines().collect();
    let new: Vec<&str> = edit.new.lines().collect();
    let kept = definitions(edit.new);
    let before = definitions(edit.old);
    let added: BTreeSet<String> = kept
        .iter()
        .filter(|def| !has(&before, def))
        .map(|def| body(&new, def.at))
        .filter(|body| !body.is_empty())
        .collect();
    let gone: Vec<Def> = definitions(edit.old)
        .into_iter()
        .filter(|def| !has(&kept, def) && !def.name.to_lowercase().starts_with("test"))
        .filter(|def| !added.contains(&body(&old, def.at)) && !brought_in(edit.new, &def.name))
        .filter(|def| {
            !edits.iter().any(|other| {
                other.path != edit.path
                    && has(&definitions(other.new), def)
                    && !has(&definitions(other.old), def)
            })
        })
        .collect();
    let names: BTreeSet<String> = gone.iter().map(|def| def.name.clone()).collect();
    gone.into_iter()
        .filter(|def| !def.owner.iter().any(|owner| names.contains(owner)))
        .collect()
}

fn put_back(edit: &Edit<'_>, def: &Def) -> String {
    let old: Vec<&str> = edit.old.lines().collect();
    let new: Vec<&str> = edit.new.lines().collect();
    let (start, end) = block(&old, def.at);
    let owner = def.owner.last().and_then(|owner| {
        definitions(edit.new)
            .into_iter()
            .find(|found| &found.name == owner)
    });
    let at = owner.map_or(new.len(), |found| block(&new, found.at).1);
    let mut lines = vec![""];
    lines.extend_from_slice(&old[start..end]);
    spliced(&new, at, at, &lines)
}

fn found(patterns: &[Regex], text: &str) -> BTreeSet<String> {
    patterns
        .iter()
        .flat_map(|pattern| pattern.captures_iter(text))
        .filter_map(|captured| captured.get(1))
        .flat_map(|names| {
            names
                .as_str()
                .split(',')
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter_map(|name| {
            let name = name.split(':').next().unwrap_or_default();
            let name = name.trim().trim_matches(['"', '\'']);
            (!name.is_empty()).then(|| name.to_owned())
        })
        .collect()
}

fn compiled(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .filter_map(|pattern| Regex::new(pattern).ok())
        .collect()
}

fn code_line(line: &&str) -> bool {
    let line = line.trim_start();
    !line.is_empty() && !line.starts_with('#') && !line.starts_with("//")
}

fn keyword(line: &str, rust: bool) -> Option<&'static str> {
    let line = line.trim_start().trim_start_matches(['}', ' ']);
    if rust && line.contains("=>") {
        return Some("=>");
    }
    BRANCHES.into_iter().find(|word| {
        line.strip_prefix(word)
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    })
}

fn fallbacks(lines: &[&str]) -> usize {
    lines
        .iter()
        .map(|line| {
            line.matches(" or ").count() + line.matches("||").count() + line.matches("??").count()
        })
        .sum()
}

fn defaults(lines: &[&str]) -> usize {
    lines
        .iter()
        .filter(|line| {
            let line = crate::receipt::code::bare(line);
            ["def ", "function ", "fn "]
                .iter()
                .any(|word| line.starts_with(word))
        })
        .map(|line| line.matches('=').count())
        .sum()
}

fn shown(line: &str) -> String {
    let line = line.trim().trim_end_matches(['{', ':']).trim_end();
    line.chars().take(SHOWN).collect()
}

fn lost(edit: &Edit<'_>, deleted: &[&str], added: &[&str], keys: &[Regex]) -> Option<String> {
    let rust = edit.path.ends_with(".rs");
    let whole = found(keys, edit.new);
    let gone = deleted
        .iter()
        .filter(|line| code_line(line))
        .flat_map(|line| found(keys, line))
        .find(|key| !whole.contains(key) && !edit.new.contains(&format!("\"{key}\"")));
    if let Some(key) = gone.filter(|key| !edit.new.contains(&format!("'{key}'"))) {
        return Some(format!("`{key}`"));
    }
    let count = |lines: &[&str], word: &str| {
        lines
            .iter()
            .filter(|line| code_line(line) && keyword(line, rust) == Some(word))
            .count()
    };
    let branch = deleted.iter().filter(|line| code_line(line)).find(|line| {
        keyword(line, rust).is_some_and(|word| count(deleted, word) > count(added, word))
    });
    if let Some(line) = branch {
        return Some(format!("`{}`", shown(line)));
    }
    let weaker = fallbacks(deleted) > fallbacks(added) || defaults(deleted) > defaults(added);
    weaker
        .then(|| deleted.iter().find(|line| code_line(line)))
        .flatten()
        .map(|line| format!("`{}`", shown(line)))
}

fn added_lines(edit: &Edit<'_>) -> Vec<String> {
    let mut options = diffy::DiffOptions::new();
    options.set_context_len(0);
    let (old, new) = (
        joined(&edit.old.lines().collect::<Vec<_>>()),
        joined(&edit.new.lines().collect::<Vec<_>>()),
    );
    options
        .create_patch(&old, &new)
        .hunks()
        .iter()
        .flat_map(|hunk| hunk.lines())
        .filter_map(|line| match line {
            diffy::Line::Insert(text) => Some(text.trim()),
            _ => None,
        })
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .collect()
}

fn new_helpers<'a>(edit: &Edit<'a>) -> Vec<(String, Vec<&'a str>)> {
    let was: BTreeSet<String> = definitions(edit.old)
        .into_iter()
        .map(|def| def.name)
        .collect();
    let new: Vec<&str> = edit.new.lines().collect();
    definitions(edit.new)
        .into_iter()
        .filter(|def| !was.contains(&def.name))
        .map(|def| {
            let (start, end) = block(&new, def.at);
            (def.name, new[start..end].to_vec())
        })
        .collect()
}

fn hunked(
    edit: &Edit<'_>,
    skip: &[(usize, usize)],
    keys: &[Regex],
    arrived: &BTreeSet<String>,
) -> Vec<Candidate> {
    let old: Vec<&str> = edit.old.lines().collect();
    let new: Vec<&str> = edit.new.lines().collect();
    let (was, is) = (joined(&old), joined(&new));
    let helpers = new_helpers(edit);
    let mut options = diffy::DiffOptions::new();
    options.set_context_len(0);
    let patch = options.create_patch(&was, &is);
    let mut candidates = Vec::new();
    for hunk in patch.hunks() {
        let (before, after) = (hunk.old_range(), hunk.new_range());
        let from = before
            .start()
            .saturating_sub(usize::from(!before.is_empty()));
        let to = after.start().saturating_sub(usize::from(!after.is_empty()));
        if skip
            .iter()
            .any(|(a, b)| from >= *a && from + before.len() <= *b)
        {
            continue;
        }
        let Some(deleted) = old.get(from..from + before.len()) else {
            continue;
        };
        let Some(added) = new.get(to..to + after.len()) else {
            continue;
        };
        let held = definitions(edit.old)
            .into_iter()
            .rev()
            .find(|def| {
                let (start, end) = block(&old, def.at);
                start <= from && from < end
            })
            .and_then(|def| {
                let now = definitions(edit.new)
                    .into_iter()
                    .find(|found| found.name == def.name && found.owner == def.owner)?;
                Some((def.at, block(&new, now.at)))
            });
        let delegated: Vec<&str> = held
            .iter()
            .flat_map(|(_, (start, end))| {
                let calls = new[*start..*end].join("\n");
                helpers
                    .iter()
                    .filter(move |(name, _)| calls.contains(&format!("{name}(")))
                    .flat_map(|(_, body)| body.iter().copied())
            })
            .collect();
        let what = if delegated.is_empty() {
            let left: Vec<&str> = deleted
                .iter()
                .copied()
                .filter(|line| !arrived.contains(line.trim()))
                .collect();
            lost(edit, &left, added, keys)
        } else {
            let added: Vec<&str> = added.iter().copied().chain(delegated).collect();
            lost(edit, deleted, &added, keys)
        };
        let Some(what) = what else {
            continue;
        };
        let enclosing = held.map(|(at, (start, end))| {
            let restored = text_of(&old, at);
            let restored: Vec<&str> = restored.lines().collect();
            spliced(&new, start, end, &restored)
        });
        candidates.push(Candidate {
            what,
            path: edit.path.to_owned(),
            variant: spliced(&new, to, to + after.len(), deleted),
            whole: enclosing,
        });
    }
    candidates
}

pub(crate) fn candidates(edits: &[Edit<'_>]) -> Vec<Candidate> {
    let keys = compiled(&KEYS);
    let exports = compiled(&EXPORTS);
    let mut all = Vec::new();
    let arrived: BTreeSet<String> = edits
        .iter()
        .flat_map(|edit| {
            let moved = new_helpers(edit)
                .into_iter()
                .flat_map(|(_, body)| body)
                .map(|line| line.trim().to_owned());
            added_lines(edit).into_iter().chain(moved)
        })
        .collect();
    for edit in edits {
        let old: Vec<&str> = edit.old.lines().collect();
        let mut skip = Vec::new();
        for def in lost_definitions(edits, edit) {
            skip.push(block(&old, def.at));
            all.push(Candidate {
                what: format!("`{}`", def.name),
                path: edit.path.to_owned(),
                variant: put_back(edit, &def),
                whole: None,
            });
        }
        let still = found(&exports, edit.new);
        let dropped: Vec<String> = found(&exports, edit.old)
            .into_iter()
            .filter(|name| !still.contains(name))
            .filter(|name| !all.iter().any(|c| c.what == format!("`{name}`")))
            .collect();
        if let Some(name) = dropped.first() {
            all.push(Candidate {
                what: format!("the export `{name}`"),
                path: edit.path.to_owned(),
                variant: joined(&old),
                whole: None,
            });
        }
        all.extend(hunked(edit, &skip, &keys, &arrived));
    }
    let mut seen = BTreeSet::new();
    all.retain(|c| seen.insert((c.path.clone(), c.variant.clone())));
    all.truncate(MAX_CANDIDATES);
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_pattern_compiles() {
        assert_eq!(compiled(&KEYS).len(), KEYS.len());
        assert_eq!(compiled(&EXPORTS).len(), EXPORTS.len());
    }

    fn named(path: &str, old: &str, new: &str) -> Vec<String> {
        candidates(&[Edit { path, old, new }])
            .into_iter()
            .map(|c| c.what)
            .collect()
    }

    #[test]
    fn what_a_change_takes_away_is_found_and_can_be_put_back() {
        let old = "def total(items):\n    if not items:\n        return 0\n    return sum(items)\n\n\ndef mean(items):\n    return total(items) / len(items)\n";
        let new = "def total(items):\n    return sum(items) + 0\n";
        let edit = Edit {
            path: "a.py",
            old,
            new,
        };
        let found = candidates(&[edit]);
        assert_eq!(
            found.iter().map(|c| c.what.as_str()).collect::<Vec<_>>(),
            ["`mean`", "`if not items`"]
        );
        assert!(found[0].variant.starts_with(new), "{}", found[0].variant);
        assert!(
            found[0]
                .variant
                .ends_with("return total(items) / len(items)\n"),
            "{}",
            found[0].variant
        );
        assert!(
            found[1]
                .variant
                .contains("    if not items:\n        return 0\n"),
            "{}",
            found[1].variant
        );
    }

    #[test]
    fn options_exports_and_fallbacks_count_as_behaviour() {
        assert_eq!(
            named(
                "a.py",
                "p.add_argument(\"--all\")\np.add_argument(\"--one\")\n",
                "p.add_argument(\"--one\")\n"
            ),
            ["`--all`"]
        );
        assert_eq!(
            named(
                "a.js",
                "function a() {}\nfunction b() {}\nmodule.exports = { a, b };\n",
                "function a() {}\nfunction b() {}\nmodule.exports = { a };\n"
            ),
            ["the export `b`"]
        );
        assert_eq!(
            named("a.js", "const n = input || 10;\n", "const n = input;\n"),
            ["`const n = input || 10;`"]
        );
    }

    #[test]
    fn a_condition_moved_into_new_code_is_not_a_removal() {
        let old =
            "def a(x):\n    if x:\n        return 1\n\n\ndef b(x):\n    if x:\n        return 2\n";
        let moved = "def h(x, n):\n    if x:\n        return n\n\n\ndef a(x):\n    return h(x, 1)\n\n\ndef b(x):\n    return h(x, 2)\n";
        assert!(named("a.py", old, moved).is_empty());
        let dropped = "def a(x):\n    return 1\n\n\ndef b(x):\n    if x:\n        return 2\n";
        assert_eq!(named("a.py", old, dropped), ["`if x`"]);
    }

    #[test]
    fn merging_copies_into_a_helper_keeps_every_case_and_dropping_one_does_not() {
        let old = "def a(x):\n    if x:\n        return 1\n    if not x:\n        return 0\n\n\ndef b(x):\n    if x:\n        return 2\n    if not x:\n        return 0\n";
        let call = "def a(x):\n    return h(x, 1)\n\n\ndef b(x):\n    return h(x, 2)\n";
        let kept = format!(
            "def h(x, n):\n    if bool(x):\n        return n\n    if not x:\n        return 0\n\n\n{call}"
        );
        assert!(named("a.py", old, &kept).is_empty());
        let dropped = format!("def h(x, n):\n    if x:\n        return n\n\n\n{call}");
        assert!(!named("a.py", old, &dropped).is_empty());
    }

    #[test]
    fn a_command_or_option_dropped_on_the_way_to_something_else_is_named() {
        let old = "import argparse\n\np = argparse.ArgumentParser()\np.add_argument(\"--file\")\nsub = p.add_subparsers()\nsub.add_parser(\"add\")\nsub.add_parser(\"overdue\")\n";
        let new = "import argparse\n\np = argparse.ArgumentParser()\nsub = p.add_subparsers()\nsub.add_parser(\"add\")\nsub.add_parser(\"version\")\n";
        let found = named("cli.py", old, new).join(" ");
        assert!(
            found.contains("--file") || found.contains("overdue"),
            "{found}"
        );
    }

    #[test]
    fn rewording_moving_and_renaming_are_not_removals() {
        assert!(
            named(
                "a.py",
                "x = a + b\nif x:\n    pass\n",
                "x = b + a\nif x > 0:\n    pass\n"
            )
            .is_empty()
        );
        assert!(
            named(
                "a.py",
                "def a():\n    return 1\n",
                "def b():\n    return 1\n"
            )
            .is_empty()
        );
        assert!(
            named(
                "a.py",
                "def a():\n    return f\"{x}\"\n",
                "def a():\n    return f\"<{x}>\"\n"
            )
            .is_empty()
        );
    }
}
