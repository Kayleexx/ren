use super::removal::{Candidate, Edit};
use std::collections::BTreeSet;

const MOST: usize = 8;
const SWAPS: [(&str, &str); 6] = [
    (">=", ">"),
    ("<=", "<"),
    ("!==", "==="),
    ("===", "!=="),
    ("!=", "=="),
    ("==", "!="),
];

fn inserted(old: &str, new: &str) -> BTreeSet<usize> {
    let mut options = diffy::DiffOptions::new();
    options.set_context_len(0);
    let mut found = BTreeSet::new();
    for hunk in options.create_patch(old, new).hunks() {
        let mut at = hunk.new_range().start().saturating_sub(1);
        for line in hunk.lines() {
            match line {
                diffy::Line::Insert(_) => {
                    found.insert(at);
                    at += 1;
                }
                diffy::Line::Context(_) => at += 1,
                diffy::Line::Delete(_) => {}
            }
        }
    }
    found
}

fn quoted(line: &str, at: usize) -> bool {
    ['"', '\'', '`']
        .iter()
        .any(|quote| line[..at].matches(*quote).count() % 2 == 1)
}

fn code(line: &str) -> bool {
    let line = line.trim_start();
    !["#", "//", "/*", "*", "import ", "from ", "use "]
        .iter()
        .any(|start| line.starts_with(start))
}

fn swapped(line: &str) -> Option<String> {
    let (at, from, to) = SWAPS
        .iter()
        .filter_map(|(from, to)| line.find(from).map(|at| (at, *from, *to)))
        .min_by_key(|(at, from, _)| (*at, usize::MAX - from.len()))?;
    (!quoted(line, at)).then(|| format!("{}{to}{}", &line[..at], &line[at + from.len()..]))
}

fn counted(line: &str) -> Option<String> {
    let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    let bytes = line.as_bytes();
    let start = (0..bytes.len()).find(|&at| {
        bytes[at].is_ascii_digit()
            && !line[..at].chars().next_back().is_some_and(word)
            && !quoted(line, at)
    })?;
    let digits = line[start..]
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(line.len() - start);
    let end = start + digits;
    if line[end..].chars().next().is_some_and(word) {
        return None;
    }
    let number: u64 = line[start..end].parse().ok()?;
    Some(format!(
        "{}{}{}",
        &line[..start],
        number.checked_add(1)?,
        &line[end..]
    ))
}

fn emptied(path: &str, line: &str) -> Option<String> {
    let nothing = match path.rsplit('.').next() {
        Some("py") => "return None",
        Some("js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs") => "return;",
        _ => return None,
    };
    let body = line.trim_start();
    let value = body.strip_prefix("return ")?;
    let whole = !value.trim_end().ends_with(['(', '[', '{', ',', '\\']);
    let indent = &line[..line.len() - body.len()];
    (whole && !["None", "None;"].contains(&value.trim())).then(|| format!("{indent}{nothing}"))
}

pub(crate) fn mutants(edits: &[Edit<'_>]) -> Vec<Candidate> {
    let mut found = Vec::new();
    for edit in edits {
        let lines: Vec<&str> = edit.new.lines().collect();
        for at in inserted(edit.old, edit.new) {
            let Some(line) = lines.get(at).copied().filter(|line| code(line)) else {
                continue;
            };
            let changed = [swapped(line), counted(line), emptied(edit.path, line)];
            for changed in changed.into_iter().flatten() {
                let mut wrong = lines.clone();
                wrong[at] = &changed;
                let mut variant = wrong.join("\n");
                variant.push('\n');
                found.push(Candidate {
                    what: format!("`{}` also passes as `{}`", line.trim(), changed.trim()),
                    path: edit.path.to_owned(),
                    variant,
                    whole: None,
                });
            }
        }
    }
    found.truncate(MOST);
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrong(path: &str, new: &str) -> Vec<String> {
        mutants(&[Edit { path, old: "", new }])
            .into_iter()
            .map(|c| c.variant.trim_end().to_owned())
            .collect()
    }

    #[test]
    fn a_comparison_a_number_and_a_return_value_are_each_made_wrong() {
        assert_eq!(
            wrong("a.py", "if n >= 10:\n"),
            ["if n > 10:", "if n >= 11:"]
        );
        assert_eq!(wrong("a.py", "    return total\n"), ["    return None"]);
        assert_eq!(wrong("a.ts", "hits += 1;\n"), ["hits += 2;"]);
        assert!(wrong("a.py", "# retry 3 times\nimport os\n").is_empty());
        assert!(wrong("a.py", "name = \"utf8 == 3\"\nx1 = utf8\n").is_empty());
    }
}
