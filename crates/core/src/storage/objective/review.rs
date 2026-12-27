use super::*;
use protocol::RequirementView;

const REVIEW: &str = "review:";
const REVIEW_TRIES: u32 = 3;
const DENIED: &str = "user denied";
const REVIEWED_AFTER: &str = "c.created_at >= coalesce((SELECT max(o.created_at)
    FROM tool_operations o JOIN tasks t ON t.id = o.task_id
    WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
      AND o.superseded = 0), 0)";

pub(in crate::storage) fn neutral(
    tx: &Tx<'_>,
    root: RunId,
    task: &str,
) -> Result<Option<String>, StorageError> {
    let asked = task
        .get(..REVIEW.len())
        .is_some_and(|t| t.eq_ignore_ascii_case(REVIEW));
    if !asked || !coordinator(tx, root)? {
        return Ok(None);
    }
    let goal: String = tx.query_row(
        "SELECT goal FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?;
    let mut text = format!(
        "Review: check each statement below yourself, from its sources. You are deliberately not \
         told what anyone concluded.\nThey belong to this objective: {}\nStatements:\n",
        goal.chars().take(MAX_TEXT).collect::<String>()
    );
    let mut source = tx.prepare_cached(
        "SELECT json_extract(o.arguments_json, '$.path') FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.call_id = ?2 AND o.superseded = 0",
    )?;
    let mut first = String::new();
    for r in requirements(tx, root)? {
        if r.state != RequirementState::Done {
            continue;
        }
        if first.is_empty() {
            first.clone_from(&r.id);
        }
        let mut paths = Vec::new();
        for call in &r.evidence {
            let path: Option<String> = source
                .query_row(params![root.to_string(), call], |row| row.get(0))
                .optional()?
                .flatten();
            paths.extend(path);
        }
        paths.dedup();
        let from = if paths.is_empty() {
            String::new()
        } else {
            format!(" (see {})", paths.join(", "))
        };
        text.push_str(&format!("- {}: {}{from}\n", r.id, r.text));
    }
    text.push_str(&format!(
        "Answer with one line for each id, such as `{first}: confirmed`, `{first}: refuted` or \
         `{first}: unclear`, each followed by a short exact quote from the source that shows it.",
    ));
    text.truncate(text.floor_char_boundary(protocol::MAX_TASK_BYTES));
    Ok((!first.is_empty()).then_some(text))
}

fn verdict(report: &str, id: &str) -> Option<Support> {
    report.lines().find_map(|line| {
        let said = line
            .trim_matches(|c: char| !c.is_alphanumeric())
            .strip_prefix(id)?
            .trim_start_matches(['*', '`', ' '])
            .strip_prefix(':')?
            .trim_start_matches(['*', '`', ' '])
            .to_lowercase();
        if said.starts_with("confirmed") {
            Some(Support::Reviewed)
        } else if said.starts_with("refuted") {
            Some(Support::Disputed)
        } else {
            None
        }
    })
}

pub(super) fn apply(
    tx: &Tx<'_>,
    root: RunId,
    found: &mut [RequirementView],
) -> Result<(), StorageError> {
    let report: Option<String> = tx
        .query_row(
            &format!(
                "SELECT coalesce(c.result, '') FROM runs c
                 WHERE c.parent_run = ?1 AND c.status = 'completed'
                   AND lower(substr(c.input, 1, 7)) = ?2 AND {REVIEWED_AFTER}
                 ORDER BY c.rowid DESC LIMIT 1"
            ),
            params![root.to_string(), REVIEW],
            |row| row.get(0),
        )
        .optional()?;
    let Some(report) = report else {
        return Ok(());
    };
    for r in found
        .iter_mut()
        .filter(|r| r.state == RequirementState::Done)
    {
        let said = verdict(&report, &r.id);
        r.reviewed = said.is_some();
        if said == Some(Support::Disputed) || r.support != Some(Support::Checked) {
            r.support = said.or(r.support);
        }
    }
    Ok(())
}

pub(in crate::storage) fn review_report(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<Option<String>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT coalesce(result, '') FROM runs WHERE parent_run = ?1 AND status = 'completed'
               AND lower(substr(input, 1, 7)) = ?2 ORDER BY rowid DESC LIMIT 1",
            params![root.to_string(), REVIEW],
            |row| row.get::<_, String>(0),
        )
        .optional()?
        .map(|text| text.chars().take(MAX_TEXT).collect()))
}

pub(in crate::storage) fn review_pending(
    tx: &Tx<'_>,
    execution: &Execution,
) -> Result<bool, StorageError> {
    let root = execution.run;
    let wanted: bool = tx.query_row(
        "SELECT review FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?;
    if !wanted {
        return Ok(false);
    }
    let reviewed: bool = tx.query_row(
        &format!(
            "SELECT EXISTS (SELECT 1 FROM runs c WHERE c.parent_run = ?1 AND c.status = 'completed'
                 AND lower(substr(c.input, 1, 7)) = ?2 AND {REVIEWED_AFTER})"
        ),
        params![root.to_string(), REVIEW],
        |row| row.get(0),
    )?;
    if reviewed || gave_up(tx, root)? {
        return Ok(false);
    }
    let reviewers: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM agents a WHERE a.status != 'disabled'
             AND a.workspace_id = (SELECT x.workspace_id FROM agents x
                 JOIN sessions s ON s.agent_id = x.id WHERE s.id = ?1)
             AND a.id != (SELECT agent_id FROM sessions WHERE id = ?1))",
        [execution.session.to_string()],
        |row| row.get(0),
    )?;
    Ok(reviewers)
}

fn gave_up(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs c WHERE c.parent_run = ?1
                AND c.status IN ('failed', 'cancelled') AND lower(substr(c.input, 1, 7)) = ?2)
             OR (SELECT count(*) >= ?3 OR coalesce(max(instr(o.outcome_json, ?4)), 0) > 0
                 FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = ?1 AND o.tool = 'delegate' AND o.status = 'failed'
                   AND o.superseded = 0
                   AND lower(substr(json_extract(o.arguments_json, '$.task'), 1, 7)) = ?2)",
        params![root.to_string(), REVIEW, REVIEW_TRIES, DENIED],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
mod tests {
    use super::{Support, verdict};

    #[test]
    fn a_verdict_is_read_only_from_a_line_about_that_requirement() {
        let report = "I looked at both.\n- **r1**: Confirmed, \"value: OAK\"\n`r2`: refuted\nr10: confirmed\nr3: unclear";
        assert_eq!(verdict(report, "r1"), Some(Support::Reviewed));
        assert_eq!(verdict(report, "r2"), Some(Support::Disputed));
        assert_eq!(verdict(report, "r3"), None);
        assert_eq!(verdict(report, "r4"), None);
    }
}
