use super::*;

const MAX_REPORT: usize = 32 * 1024;
const GATHER_MS: i64 = 3000;

pub(in crate::storage) fn active_helpers(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<(u32, u32), StorageError> {
    Ok(tx.query_row(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT (SELECT count(*) FROM tree JOIN runs r ON r.id = tree.id
                 WHERE r.id != ?1 AND r.status IN ('queued', 'running', 'waiting')),
                helpers FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub(super) fn holders(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<Vec<(RunId, String, Vec<String>)>, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT r.id, a.name, o.arguments_json FROM tree JOIN runs r ON r.id = tree.id
         JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
         JOIN tool_operations o ON o.id = r.parent_operation
         WHERE r.id != ?1 AND r.status IN ('queued', 'running', 'waiting') ORDER BY r.rowid",
    )?;
    let rows = statement
        .query_map([root.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(run, agent, arguments)| {
            let ids = serde_json::from_str::<Delegation>(&arguments)
                .map(|given| given.requirements)
                .unwrap_or_default();
            Ok((parse_id(run)?, agent, ids))
        })
        .collect()
}

pub(in crate::storage) fn taken(
    tx: &Tx<'_>,
    parent: RunId,
    wanted: &[String],
) -> Result<Option<String>, StorageError> {
    if wanted.is_empty() || !super::coordinator(tx, parent)? {
        return Ok(None);
    }
    let known = requirements(tx, parent)?;
    let held = holders(tx, parent)?;
    for id in wanted {
        let Some(r) = known.iter().find(|r| r.id == *id) else {
            let ids: Vec<&str> = known.iter().map(|r| r.id.as_str()).collect();
            return Ok(Some(format!(
                "there is no requirement {id}; recorded ids: {}",
                ids.join(", ")
            )));
        };
        if r.removed {
            return Ok(Some(format!("the user removed {id}; do not assign it")));
        }
        if let Some(first) = r.waits.iter().find(|first| !wanted.contains(first)) {
            return Ok(Some(format!(
                "do not assign {id} yet: it waits for {first}; finish that first or assign both \
                 to one helper"
            )));
        }
        if let Some((_, agent, _)) = held.iter().find(|(_, _, ids)| ids.contains(id)) {
            return Ok(Some(format!(
                "{id} is already assigned to @{agent}; wait for its report or stop it first"
            )));
        }
    }
    Ok(None)
}

pub(super) fn stop_working_on(
    tx: &Tx<'_>,
    root: RunId,
    history: &[super::edits::Edit],
) -> Result<(), StorageError> {
    let said = super::edits::said(history);
    let latest = history.last();
    let gone = |id: &String| match latest.map(|edit| &edit.change) {
        Some(super::edits::Change::Goal { kept, .. }) => !kept.contains(id),
        _ => said
            .get(id.as_str())
            .is_some_and(|s| s.removed || latest.is_some_and(|edit| s.revision == edit.revision)),
    };
    for (run, _, ids) in holders(tx, root)? {
        if !ids.is_empty()
            && ids.iter().all(gone)
            && !crate::storage::is_terminal(crate::storage::execution::run_status(tx, run)?)
        {
            finish(tx, run, RunState::Cancelled, None, None)?;
        }
    }
    Ok(())
}

pub(in crate::storage) fn assigned(agent: &AgentName, call: &str) -> String {
    format!(
        "assigned to @{agent}; its report arrives as a message when it is done (cite it as {call}). \
         Carry on with other work meanwhile."
    )
}

pub(in crate::storage) fn deliver(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.id, a.name, c.status, coalesce(c.result, c.error, ''), o.call_id FROM runs c
         JOIN tool_operations o ON o.id = c.parent_operation
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         WHERE c.parent_run = ?1 AND o.status = 'succeeded' AND o.superseded = 0
           AND c.status IN ('completed', 'failed', 'cancelled')
           AND (c.delivered = 0 OR EXISTS (SELECT 1 FROM session_messages m
               WHERE m.session_id = ?2 AND m.seq = c.delivered AND m.superseded = 1))
         ORDER BY c.rowid",
    )?;
    let finished = statement
        .query_map(
            params![execution.run.to_string(), execution.session.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for (child, agent, mut status, mut text, call) in finished {
        if let Some(reason) = crate::storage::delegate::crossing(tx, parse_id(child.clone())?)? {
            (status, text) = ("failed".to_owned(), reason);
        }
        crate::storage::runs::truncate(&mut text, MAX_REPORT);
        let body = match status.as_str() {
            "completed" => format!("Report from @{agent} (cite it as {call}):\n{text}"),
            _ => format!("@{agent} did not finish the work assigned in {call}: {text}"),
        };
        let body = crate::storage::origin::report(tx, parse_id(child.clone())?)? + &body;
        append(
            tx,
            execution.session,
            execution.run,
            &Message::new(Role::User, body),
            None,
        )?;
        let seq: i64 = tx.query_row(
            "SELECT max(seq) FROM session_messages WHERE session_id = ?1",
            [execution.session.to_string()],
            |row| row.get(0),
        )?;
        tx.execute(
            "UPDATE runs SET delivered = ?2 WHERE id = ?1",
            params![child, seq],
        )?;
    }
    Ok(())
}

pub(in crate::storage) fn undelivered(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
             WHERE c.parent_run = ?1 AND c.delivered = 0
               AND o.status = 'succeeded' AND o.superseded = 0
               AND c.status IN ('completed', 'failed', 'cancelled'))",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

pub(in crate::storage) fn reported(
    tx: &Tx<'_>,
    parent: RunId,
    outcome: RunState,
) -> Result<(), StorageError> {
    let was_waiting = run_status(tx, parent)? == RunState::Waiting;
    wake(tx, parent)?;
    let more = outcome == RunState::Completed
        && !crate::storage::finish::unfinished_children(tx, parent)?.is_empty();
    if !more {
        tx.execute(
            "UPDATE tasks SET lease_until = NULL WHERE run_id = ?1 AND status = 'ready'",
            [parent.to_string()],
        )?;
    } else if was_waiting {
        tx.execute(
            "UPDATE tasks SET lease_until = ?2 WHERE run_id = ?1 AND status = 'ready'",
            params![parent.to_string(), tx.now().0.saturating_add(GATHER_MS)],
        )?;
    }
    Ok(())
}

pub(in crate::storage) fn wake(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    if run_status(tx, run)? != RunState::Waiting || budget::stopped(tx, run)?.is_some() {
        return Ok(());
    }
    let asked: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE run_id = ?1 AND status = 'pending')",
        [run.to_string()],
        |row| row.get(0),
    )?;
    if asked {
        return Ok(());
    }
    let task: String = tx.query_row(
        "SELECT id FROM tasks WHERE run_id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    set_task(tx, parse_id(task)?, TaskState::Ready)?;
    let running = RunState::Waiting.transition(RunState::Running)?;
    tx.execute(
        "UPDATE runs SET status = ?2 WHERE id = ?1",
        params![run.to_string(), running.as_str()],
    )?;
    tx.event(EventKind::RunStarted { run })?;
    Ok(())
}

pub(in crate::storage) fn parked(tx: &Tx<'_>, root: RunId) -> Result<Vec<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT r.id FROM tree JOIN runs r ON r.id = tree.id JOIN tasks t ON t.run_id = r.id
         WHERE r.status = 'waiting' AND t.wait_reason = ?2 ORDER BY r.rowid DESC",
    )?;
    statement
        .query_map(
            params![root.to_string(), WaitReason::Input.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|id| parse_id(id?))
        .collect()
}

fn words(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub(in crate::storage) fn same_work(
    tx: &Tx<'_>,
    parent: RunId,
    agent: &AgentName,
    task: &str,
) -> Result<Option<String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.input, o.call_id FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         WHERE c.parent_run = ?1 AND a.name = ?2 AND o.superseded = 0
           AND c.status IN ('queued', 'running', 'waiting')",
    )?;
    let working = statement
        .query_map(params![parent.to_string(), agent.as_str()], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let wanted = words(task);
    Ok(working
        .into_iter()
        .find(|(input, _)| words(input) == wanted)
        .map(|(_, call)| call))
}

fn reusable(
    tx: &Tx<'_>,
    root: RunId,
    agent: &str,
    task: &str,
) -> Result<Option<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.id, c.input, c.config_json FROM runs c
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         JOIN objectives o ON o.run_id = c.parent_run
         WHERE c.parent_run = ?1 AND lower(a.name) = lower(?2) AND c.status = 'completed'
           AND c.outdated = 0 AND c.withheld = 0
           AND c.created_at >= coalesce(o.revised_at, 0)
         ORDER BY c.rowid DESC",
    )?;
    let candidates = statement
        .query_map(params![root.to_string(), agent], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let wanted = words(task);
    for (child, input, config) in candidates {
        if words(&input) != wanted {
            continue;
        }
        let child: RunId = parse_id(child)?;
        let pinned = config
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
            .and_then(|config| config["agent_config_version"].as_u64());
        let current: i64 = tx.query_row(
            "SELECT max(c.version) FROM agent_config_versions c JOIN agents a ON a.id = c.agent_id
             WHERE lower(a.name) = lower(?1) AND a.workspace_id = (SELECT a2.workspace_id
                 FROM runs r JOIN sessions s ON s.id = r.session_id JOIN agents a2 ON a2.id = s.agent_id
                 WHERE r.id = ?2)",
            params![agent, root.to_string()],
            |row| row.get(0),
        )?;
        let owner: String = tx.query_row(
            "SELECT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [root.to_string()],
            |row| row.get(0),
        )?;
        if pinned == Some(current.unsigned_abs())
            && !crate::storage::history::barred(tx, &owner, child)?
            && crate::storage::delegate::crossing(tx, child)?.is_none()
            && crate::storage::freshness::completed_holds(tx, child)?
        {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

impl Database {
    pub fn reusable_report(
        &mut self,
        execution: &Execution,
        agent: &str,
        task: &str,
    ) -> Result<Option<(RunId, Vec<crate::storage::Observed>)>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if !coordinator(tx, execution.run)? {
                return Ok(None);
            }
            match reusable(tx, execution.run, agent, task)? {
                None => Ok(None),
                Some(child) => Ok(Some((
                    child,
                    crate::storage::freshness::observed(tx, child)?,
                ))),
            }
        })
    }

    pub fn reuse_report(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        child: RunId,
        agent: &str,
        task: &str,
    ) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if reusable(tx, execution.run, agent, task)? != Some(child) {
                return Ok(false);
            }
            let (name, mut result): (String, String) = tx.query_row(
                "SELECT a.name, coalesce(c.result, '') FROM runs c JOIN sessions s ON s.id = c.session_id
                 JOIN agents a ON a.id = s.agent_id WHERE c.id = ?1",
                [child.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            crate::storage::runs::truncate(&mut result, MAX_REPORT);
            let output = format!(
                "Report from @{name}, reused: it already did this for this objective and nothing \
                 it relied on has changed (cite it as {call}):\n{result}"
            );
            let output = crate::storage::origin::report(tx, child)? + &output;
            let session = execution.session.to_string();
            crate::storage::finish::answer_call(tx, execution.run, &session, &operation.to_string(), call, true, &output)?;
            Ok(true)
        })
    }

    pub fn stop_helper_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        cited: &str,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let child: Option<(String, String)> = tx
                .query_row(
                    "SELECT c.id, c.status FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
                     WHERE c.parent_run = ?1 AND o.call_id = ?2 AND o.superseded = 0",
                    params![execution.run.to_string(), cited],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (succeeded, text) = match child {
                None => (false, format!("error: no helper was assigned in {cited}")),
                Some((child, status)) => {
                    let state = RunState::parse(&status).ok_or(StorageError::Value(status))?;
                    if crate::storage::is_terminal(state) {
                        (true, "that helper had already finished".to_owned())
                    } else {
                        finish(tx, parse_id(child)?, RunState::Cancelled, None, Some("stopped by the coordinator"))?;
                        (true, "stopped; anything it already reported is kept".to_owned())
                    }
                }
            };
            let session = execution.session.to_string();
            crate::storage::finish::answer_call(tx, execution.run, &session, &operation.to_string(), call, succeeded, &text)
        })
    }
}
