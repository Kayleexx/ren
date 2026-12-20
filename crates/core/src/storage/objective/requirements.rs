use super::*;

const MAX_REQUIREMENTS: usize = 100;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    path: String,
    contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    id: String,
    text: Option<String>,
    state: String,
    #[serde(default, deserialize_with = "listed")]
    evidence: Vec<String>,
    note: Option<String>,
    check: Option<Check>,
}

fn listed<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Given {
        Many(Vec<String>),
        One(String),
    }
    Ok(match Given::deserialize(from)? {
        Given::Many(items) => items,
        Given::One(text) => serde_json::from_str::<Vec<String>>(&text).unwrap_or_else(|_| {
            text.split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect()
        }),
    })
}

const MIN_QUOTE: usize = 8;
const LISTED_CALLS: u32 = 8;

fn recorded(outcome: &str) -> Option<u32> {
    let after = outcome.split_once("(revision ")?.1;
    after[..after.find(|c: char| !c.is_ascii_digit())?]
        .parse()
        .ok()
}

fn resolved(outcome: &str) -> Option<Vec<String>> {
    let list = outcome.split_once("; evidence ")?.1.trim_end_matches('"');
    Some(list.split_whitespace().map(str::to_owned).collect())
}

fn citable(tx: &Tx<'_>, root: RunId) -> Result<String, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT o.call_id, o.tool, substr(o.arguments_json, 1, 60) FROM tree
         JOIN tasks t ON t.run_id = tree.id JOIN tool_operations o ON o.task_id = t.id
         WHERE o.status = 'succeeded' AND o.superseded = 0
           AND o.tool NOT IN ('progress', 'stop_helper')
         ORDER BY o.rowid DESC LIMIT ?2",
    )?;
    let calls = statement
        .query_map(params![root.to_string(), LISTED_CALLS], |row| {
            Ok(format!(
                "{} = {} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(if calls.is_empty() {
        "no call has succeeded yet".to_owned()
    } else {
        format!("recent calls you can cite by id: {}", calls.join("; "))
    })
}

fn needle(quote: &str) -> String {
    quote
        .chars()
        .filter(|c| !c.is_whitespace())
        .flat_map(char::to_lowercase)
        .collect()
}

fn resolve(tx: &Tx<'_>, root: RunId, evidence: &str) -> Result<Option<String>, StorageError> {
    if cited(tx, root, evidence)? {
        return Ok(Some(evidence.to_owned()));
    }
    for token in evidence.split(|c: char| c.is_whitespace() || ",:;()[]".contains(c)) {
        if token.len() > 2 && cited(tx, root, token)? {
            return Ok(Some(token.to_owned()));
        }
    }
    if let Some((tool, arguments)) = evidence.trim().split_once(' ')
        && let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments)
    {
        let call: Option<String> = tx
            .query_row(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT o.call_id FROM tree JOIN tasks t ON t.run_id = tree.id
                 JOIN tool_operations o ON o.task_id = t.id
                 WHERE o.tool = ?2 AND o.arguments_json = ?3 AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid DESC LIMIT 1",
                params![root.to_string(), tool, arguments.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(call) = call.filter(|call| !call.is_empty()) {
            return Ok(Some(call));
        }
    }
    let needle = needle(evidence);
    if needle.chars().count() < MIN_QUOTE {
        return Ok(None);
    }
    let flat = |column: &str| {
        format!(
            "replace(replace(replace(replace(lower({column}), ' ', ''), '\\n', ''), char(10), ''), '\\t', '')"
        )
    };
    let call: Option<String> = tx
        .query_row(
            &format!(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT o.call_id FROM tree JOIN tasks t ON t.run_id = tree.id
                 JOIN tool_operations o ON o.task_id = t.id
                 LEFT JOIN runs c ON c.parent_operation = o.id
                 WHERE o.status = 'succeeded' AND o.superseded = 0
                   AND o.tool NOT IN ('progress', 'stop_helper')
                   AND (instr({}, ?2) > 0
                        OR (c.status = 'completed' AND c.outdated = 0 AND instr({}, ?2) > 0))
                 ORDER BY o.rowid DESC LIMIT 1",
                flat("o.outcome_json"),
                flat("c.result")
            ),
            params![root.to_string(), needle],
            |row| row.get(0),
        )
        .optional()?;
    match call {
        Some(call) if cited(tx, root, &call)? => Ok(Some(call)),
        _ => Ok(None),
    }
}

fn cited(tx: &Tx<'_>, root: RunId, call: &str) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT EXISTS (
             SELECT 1 FROM tree JOIN tasks t ON t.run_id = tree.id
             JOIN tool_operations o ON o.task_id = t.id
             WHERE o.call_id = ?2 AND o.status = 'succeeded' AND o.superseded = 0
               AND o.tool NOT IN ('progress', 'stop_helper')
               AND (o.tool != 'delegate' OR NOT EXISTS (
                   SELECT 1 FROM runs c WHERE c.parent_operation = o.id
                   AND (c.status != 'completed' OR c.outdated = 1))))",
        params![root.to_string(), call],
        |row| row.get(0),
    )?)
}

pub(in crate::storage) fn requirements(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<Vec<RequirementView>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT o.arguments_json, coalesce(o.outcome_json, '') FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
           AND o.superseded = 0 ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([root.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut order = Vec::new();
    let mut found: BTreeMap<String, RequirementView> = BTreeMap::new();
    for (arguments, outcome) in rows {
        let Ok(update) = serde_json::from_str::<Progress>(&arguments) else {
            continue;
        };
        let Some(state) = RequirementState::parse(&update.state) else {
            continue;
        };
        let entry = found.entry(update.id.clone()).or_insert_with(|| {
            order.push(update.id.clone());
            RequirementView {
                id: update.id.clone(),
                text: String::new(),
                state,
                support: None,
                evidence: Vec::new(),
                note: None,
                revision: 1,
                check: None,
            }
        });
        if let Some(text) = update.text {
            entry.text = text;
        }
        entry.state = state;
        if !update.evidence.is_empty() || state != RequirementState::Done {
            entry.evidence = update.evidence;
        }
        entry.note = update.note;
        if let Some(check) = update.check {
            entry.check = Some(format!("{} contains {:?}", check.path, check.contains));
        }
        if let Some(calls) = resolved(&outcome) {
            entry.evidence = calls;
        }
        entry.revision = recorded(&outcome).unwrap_or(entry.revision);
    }
    let checks: BTreeMap<String, bool> = tx
        .query_row(
            "SELECT checks FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let completed = run_status(tx, root)? == RunState::Completed;
    let mut views = Vec::new();
    for id in order {
        let Some(mut view) = found.remove(&id) else {
            continue;
        };
        if view.state == RequirementState::Done {
            let mut support = Support::Claimed;
            if !view.evidence.is_empty() {
                let mut all = true;
                for call in &view.evidence {
                    all &= cited(tx, root, call)?;
                }
                if all {
                    support = if completed {
                        Support::Current
                    } else {
                        Support::Evidenced
                    };
                }
            }
            match checks.get(&view.id) {
                Some(true) => support = Support::Checked,
                Some(false) => view.note = Some("Ren's check of this did not pass".to_owned()),
                None => {}
            }
            view.support = Some(support);
        }
        views.push(view);
    }
    Ok(views)
}

pub(in crate::storage) fn outstanding(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    let current = revision(tx, root)?;
    Ok(requirements(tx, root)?.iter().any(|r| {
        r.revision == current
            && (r.state == RequirementState::Pending
                || (r.state == RequirementState::Done
                    && r.check.is_some()
                    && r.support != Some(Support::Checked)))
    }))
}

fn check_update(
    tx: &Tx<'_>,
    root: RunId,
    update: &Progress,
) -> Result<Result<String, String>, StorageError> {
    let Some(state) = RequirementState::parse(&update.state) else {
        return Ok(Err(
            "state must be pending, done, blocked or dropped".to_owned()
        ));
    };
    let id = update.id.trim();
    if id.is_empty() || id.len() > 40 || update.text.as_ref().is_some_and(|t| t.len() > MAX_TEXT) {
        return Ok(Err(format!(
            "give a short id and at most {MAX_TEXT} characters of text"
        )));
    }
    let known = requirements(tx, root)?;
    if !known.iter().any(|r| r.id == id) {
        if update.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
            return Ok(Err(format!("`{id}` is new; describe it in `text`")));
        }
        if known.len() >= MAX_REQUIREMENTS {
            return Ok(Err(format!("at most {MAX_REQUIREMENTS} requirements")));
        }
    }
    let mut missing = Vec::new();
    let mut calls = Vec::new();
    for evidence in &update.evidence {
        match resolve(tx, root, evidence)? {
            Some(call) if !calls.contains(&call) => calls.push(call),
            Some(_) => {}
            None => missing.push(evidence.as_str()),
        }
    }
    if !missing.is_empty() {
        return Ok(Err(format!(
            "not usable as evidence: {} (give the id of a successful tool call or helper report, \
             or quote at least {MIN_QUOTE} characters exactly as a result showed them; {})",
            missing.join(", "),
            citable(tx, root)?
        )));
    }
    if let Some(check) = &update.check
        && (check.path.trim().is_empty() || check.contains.is_empty())
    {
        return Ok(Err(
            "a check needs a path and the text it must contain".to_owned()
        ));
    }
    let revision = revision(tx, root)?;
    let cited = if calls.is_empty() {
        String::new()
    } else {
        format!("; evidence {}", calls.join(" "))
    };
    Ok(Ok(format!(
        "recorded {id}: {} (revision {revision}){cited}",
        state.as_str()
    )))
}

impl Database {
    pub fn progress_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        arguments: &serde_json::Value,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let root = execution.run;
            let output = match serde_json::from_value::<Progress>(arguments.clone()) {
                Err(error) => Err(format!("invalid arguments: {error}")),
                Ok(update) => check_update(tx, root, &update)?,
            };
            if output.is_ok()
                && let Some(id) = arguments["id"].as_str()
            {
                tx.execute(
                    "UPDATE objectives SET checks = json_remove(checks, '$.\"' || ?2 || '\"')
                     WHERE run_id = ?1 AND checks IS NOT NULL",
                    params![root.to_string(), id.trim()],
                )?;
            }
            let (succeeded, text) = match output {
                Ok(text) => (true, text),
                Err(error) => (false, format!("error: {error}")),
            };
            let session = execution.session.to_string();
            crate::storage::finish::answer_call(
                tx,
                root,
                &session,
                &operation.to_string(),
                call,
                succeeded,
                &text,
            )
        })
    }

    pub fn wanted_checks(
        &mut self,
        execution: &Execution,
    ) -> Result<Vec<(String, String, String)>, StorageError> {
        self.write(|tx| {
            let mut statement = tx.prepare_cached(
                "SELECT o.arguments_json FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid",
            )?;
            let mut checks = BTreeMap::new();
            for arguments in
                statement.query_map([execution.run.to_string()], |row| row.get::<_, String>(0))?
            {
                if let Ok(update) = serde_json::from_str::<Progress>(&arguments?)
                    && let Some(check) = update.check
                {
                    checks.insert(update.id, (check.path, check.contains));
                }
            }
            Ok(checks
                .into_iter()
                .map(|(id, (path, contains))| (id, path, contains))
                .collect())
        })
    }

    pub fn record_checks(
        &mut self,
        execution: &Execution,
        results: &[(String, bool)],
    ) -> Result<(), StorageError> {
        let map: BTreeMap<&str, bool> = results.iter().map(|(id, ok)| (id.as_str(), *ok)).collect();
        let json = serde_json::to_string(&map)?;
        self.write(|tx| {
            owned(tx, execution)?;
            tx.execute(
                "UPDATE objectives SET checks = ?2 WHERE run_id = ?1",
                params![execution.run.to_string(), json],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::recorded;

    #[test]
    fn the_revision_is_read_back_from_what_was_recorded() {
        assert_eq!(recorded("recorded r1: done (revision 3)"), Some(3));
        assert_eq!(recorded("\"recorded r1: done (revision 12)\""), Some(12));
        assert_eq!(recorded("error: nope"), None);
        assert_eq!(
            recorded("recorded r1: done (revision 4); evidence c1 c2"),
            Some(4)
        );
        assert_eq!(
            super::resolved("\"recorded r1: done (revision 4); evidence c1 c2\""),
            Some(vec!["c1".to_owned(), "c2".to_owned()])
        );
        assert_eq!(
            super::needle("req0.txt:92: Value:  OSPREY"),
            "req0.txt:92:value:osprey"
        );
    }
}
