use super::*;

const MAX_PARTS: usize = 20;
const NOT_ENDS: [&str; 4] = ["e.g.", "i.e.", "etc.", "vs."];

pub(super) fn item(line: &str) -> Option<&str> {
    let line = line.trim_start();
    if let Some(rest) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) {
        return Some(rest);
    }
    let rest = line.trim_start_matches(|c: char| c.is_ascii_digit());
    if rest.len() == line.len() {
        return None;
    }
    rest.strip_prefix(". ").or_else(|| rest.strip_prefix(") "))
}

fn parts(request: &str) -> Vec<String> {
    let mut parts: Vec<String> = Vec::new();
    let mut short = Vec::new();
    let mut fenced = false;
    for line in request.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let line = item(line)
            .unwrap_or(line)
            .replace(" and also ", "\n")
            .replace(" and then ", "\n")
            .replace(", then ", "\n")
            .replace("; ", "\n");
        for piece in line.lines() {
            let mut words = piece.split_whitespace().peekable();
            while let Some(word) = words.next() {
                short.push(word.to_owned());
                let ends = word.ends_with(['.', '?', '!']) && !NOT_ENDS.contains(&word);
                if (ends || words.peek().is_none()) && short.len() > 1 {
                    parts.push(std::mem::take(&mut short).join(" "));
                }
            }
        }
    }
    if !short.is_empty() {
        let tail = short.join(" ");
        match parts.last_mut() {
            Some(last) => *last = format!("{last} {tail}"),
            None => parts.push(tail),
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    parts.retain(|part| seen.insert(needle(part)));
    if parts.len() > MAX_PARTS {
        let rest = parts.split_off(MAX_PARTS - 1).join(" ");
        parts.push(rest);
    }
    parts
        .into_iter()
        .map(|part| part.chars().take(MAX_TEXT).collect())
        .collect()
}

fn changed(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM draft_runs x JOIN draft_files f ON f.draft_id = x.draft_id
                 WHERE x.run_id = ?1)
             OR EXISTS (SELECT 1 FROM edits WHERE run_id = ?1)",
        [root.to_string()],
        |row| row.get(0),
    )?)
}

pub(in crate::storage) fn unasked(tx: &Tx<'_>, root: RunId) -> Result<Vec<String>, StorageError> {
    let cut: bool = tx.query_row(
        "SELECT cut FROM runs WHERE id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?;
    if cut || edits::edits(tx, root)?.iter().any(edits::Edit::is_asked) || !changed(tx, root)? {
        return Ok(Vec::new());
    }
    let goal: String = tx.query_row(
        "WITH RECURSIVE back (id) AS (SELECT ?1
             UNION ALL SELECT r.continues FROM runs r JOIN back b ON r.id = b.id
             WHERE r.continues IS NOT NULL)
         SELECT coalesce(group_concat(goal, char(10) ORDER BY rowid), '') FROM objectives
         WHERE run_id IN back AND goal != 'continue'",
        [root.to_string()],
        |row| row.get(0),
    )?;
    let found = parts(&goal);
    if found.len() < 2 {
        return Ok(Vec::new());
    }
    let known = requirements(tx, root)?
        .iter()
        .map(|r| needle(&r.text))
        .collect::<Vec<_>>()
        .join("\n");
    Ok(found
        .into_iter()
        .filter(|part| !known.contains(&needle(part.trim_end_matches(['.', '?', '!']))))
        .collect())
}

pub(in crate::storage) fn ask_parts(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    let missing = unasked(tx, root)?;
    if missing.is_empty() {
        return Ok(false);
    }
    let current = requirements(tx, root)?;
    let ids = (1..)
        .map(|n| format!("p{n}"))
        .filter(|id| current.iter().all(|r| &r.id != id));
    let revision = revision(tx, root)?;
    let mut history = edits::edits(tx, root)?;
    history.extend(ids.zip(missing).map(|(id, text)| edits::Edit {
        revision,
        change: edits::Change::Asked { id, text },
    }));
    tx.execute(
        "UPDATE objectives SET history = ?2, listed = 1 WHERE run_id = ?1",
        params![root.to_string(), serde_json::to_string(&history)?],
    )?;
    Ok(true)
}

pub(in crate::storage) fn missing(tx: &Tx<'_>, root: RunId) -> Result<(), StorageError> {
    let mut left = requirements(tx, root)?
        .into_iter()
        .filter(|r| !r.removed && !r.state.finished())
        .map(|r| r.text)
        .collect::<Vec<_>>();
    left.extend(crate::storage::recover::set_aside(tx, root)?);
    tx.execute(
        "UPDATE objectives SET missing = ?2 WHERE run_id = ?1",
        params![
            root.to_string(),
            (!left.is_empty()).then(|| left.join("\n"))
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parts;

    #[test]
    fn a_request_is_split_into_the_users_own_words() {
        assert_eq!(
            parts("fix the rounding in split.ts"),
            ["fix the rounding in split.ts"]
        );
        assert_eq!(
            parts("Fix the rounding. Also add a --tip flag and then update the README; thanks"),
            [
                "Fix the rounding.",
                "Also add a --tip flag",
                "update the README thanks"
            ]
        );
        assert_eq!(
            parts("Please:\n- rename guest to diner\n2) keep e.g. the total as is"),
            ["Please: rename guest to diner", "keep e.g. the total as is"]
        );
        assert_eq!(
            parts("why does it fail?\n```\nError. At line 3. Bad.\n```"),
            ["why does it fail?"]
        );
        assert_eq!(parts(&"do it. ".repeat(40)), ["do it."]);
        assert_eq!(
            parts("Fix the sum. Add a flag.\nFix the sum. Add a flag."),
            ["Fix the sum.", "Add a flag."]
        );
        let many: String = (0..40).map(|n| format!("do step {n}. ")).collect();
        assert_eq!(parts(&many).len(), 20);
    }
}
