//! Ending runs, and making a waiting run claimable again.

use super::{
    StorageError, Tx,
    execution::{append, run_status, set_agent, set_task},
    learn, parse_id,
    recall::experience,
};
use crate::model::Message;
use protocol::{
    EventKind, Role, RunId,
    state::{AgentState, AttemptState, RunState, TaskState},
};
use rusqlite::{OptionalExtension, params};

/// As much of a delegated answer as any other tool result may bring into a context.
const MAX_CHILD_ANSWER: usize = 32 * 1024;

/// Moves an unfinished run and everything under it to a terminal state. Its delegated work is
/// cancelled, and a run that delegated this one receives the outcome, in the same transaction.
pub(super) fn finish(
    tx: &Tx<'_>,
    run: RunId,
    outcome: RunState,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<(), StorageError> {
    let outcome = run_status(tx, run)?.transition(outcome)?;
    let mut unfinished = outcome != RunState::Completed;
    let coordinating = super::objective::coordinating(tx, run)?;
    let aside = !super::recover::set_aside(tx, run)?.is_empty();
    if coordinating || aside {
        super::objective::missing(tx, run)?;
    }
    if !unfinished && (coordinating || aside) {
        let mut unmet = super::objective::PARTS_LEFT;
        if coordinating {
            super::kept::keep(tx, run)?;
        }
        if !aside {
            unmet = super::objective::unmet(tx, run)?;
        }
        unfinished = unmet == super::objective::PARTS_LEFT;
        tx.execute(
            "UPDATE objectives SET unmet = ?2 WHERE run_id = ?1",
            params![run.to_string(), unmet],
        )?;
    }
    if unfinished {
        tx.execute(
            "UPDATE drafts SET held = 1 WHERE state = 'open'
                 AND id IN (SELECT draft_id FROM draft_runs WHERE run_id = ?1)",
            [run.to_string()],
        )?;
    }
    let (task, agent): (String, String) = tx.query_row(
        "SELECT t.id, s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id
         JOIN tasks t ON t.run_id = r.id WHERE r.id = ?1",
        [run.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let (task_state, attempt_state, event) = match outcome {
        RunState::Completed => (
            TaskState::Completed,
            AttemptState::Succeeded,
            EventKind::RunCompleted { run },
        ),
        RunState::Cancelled => (
            TaskState::Cancelled,
            AttemptState::Cancelled,
            EventKind::RunCancelled { run },
        ),
        RunState::Failed => (
            TaskState::Failed,
            AttemptState::Failed,
            EventKind::RunFailed { run },
        ),
        RunState::Queued | RunState::Running | RunState::Waiting => {
            return Err(StorageError::Value(outcome.as_str().to_owned()));
        }
    };
    tx.execute(
        "UPDATE runs SET status = ?2, result = ?3, error = ?4 WHERE id = ?1",
        params![run.to_string(), outcome.as_str(), result, error],
    )?;
    set_task(tx, parse_id(task.clone())?, task_state)?;
    tx.execute(
        "UPDATE tasks SET claimed_by = NULL, lease_until = NULL WHERE id = ?1",
        [&task],
    )?;
    tx.execute(
        "UPDATE model_invocations SET status = 'interrupted' WHERE status = 'intent'
         AND attempt_id IN (SELECT id FROM attempts WHERE task_id = ?1)",
        [&task],
    )?;
    // An external action keeps saying it may have happened, even when the run is over.
    tx.execute(
        "UPDATE tool_operations SET status =
             CASE effect WHEN 'external' THEN 'needs_resolution' ELSE 'failed' END
         WHERE task_id = ?1 AND status = 'intent'",
        [&task],
    )?;
    tx.execute(
        "UPDATE approvals SET status = 'cancelled' WHERE run_id = ?1 AND status = 'pending'",
        [run.to_string()],
    )?;
    tx.execute(
        "UPDATE attempts SET status = ?2, ended_at = ?3 WHERE task_id = ?1 AND status = 'running'",
        params![task, attempt_state.as_str(), tx.now().0],
    )?;
    tx.execute(
        "UPDATE mailbox_messages SET consumed_at = ?3
         WHERE agent_id = ?1 AND consumed_at IS NULL
         AND json_extract(body_json, '$.run_requested') = ?2",
        params![agent, run.to_string(), tx.now().0],
    )?;
    let busy: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs r JOIN sessions s ON s.id = r.session_id
         WHERE s.agent_id = ?1 AND r.status = 'running')",
        [&agent],
        |row| row.get(0),
    )?;
    if !busy {
        set_agent(tx, &agent, AgentState::Ready)?;
    }
    tx.event(event)?;

    for child in unfinished_children(tx, run)? {
        // An earlier sibling's cascade may already have ended this one.
        if !super::is_terminal(run_status(tx, child)?) {
            finish(tx, child, RunState::Cancelled, None, None)?;
        }
    }
    report_to_parent(tx, run, outcome, result.or(error))
}

pub(super) fn awaited(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs c
             JOIN tool_operations o ON o.id = c.parent_operation
             WHERE c.parent_run = ?1 AND o.status = 'intent'
               AND c.status IN ('queued', 'running', 'waiting'))",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

pub(super) fn unfinished_children(tx: &Tx<'_>, run: RunId) -> Result<Vec<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT id FROM runs WHERE parent_run = ?1
         AND status IN ('queued', 'running', 'waiting')",
    )?;
    let ids = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.into_iter().map(parse_id).collect()
}

/// Delivers a delegated run's outcome as the result of the call that asked for it.
fn report_to_parent(
    tx: &Tx<'_>,
    run: RunId,
    outcome: RunState,
    text: Option<&str>,
) -> Result<(), StorageError> {
    let waiting_call: Option<(String, String, String, String, String, bool, String)> = tx
        .query_row(
            "SELECT p.id, p.session_id, o.id, o.call_id, a.name, p.asked, p.input FROM runs c
             JOIN runs p ON p.id = c.parent_run
             JOIN tool_operations o ON o.id = c.parent_operation
             JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
             WHERE c.id = ?1 AND o.status = 'intent'
             AND p.status IN ('queued', 'running', 'waiting')",
            [run.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )
        .optional()?;
    let Some((parent, session, operation, call, agent, asked, request)) = waiting_call else {
        let parent: Option<String> = tx
            .query_row(
                "SELECT c.parent_run FROM runs c
                 JOIN tool_operations o ON o.id = c.parent_operation AND o.status = 'succeeded'
                 WHERE c.id = ?1",
                [run.to_string()],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(parent) = parent {
            super::objective::reported(tx, parse_id(parent)?, outcome)?;
        }
        return Ok(());
    };
    tx.execute(
        "UPDATE runs SET delivered = -1 WHERE id = ?1",
        [run.to_string()],
    )?;
    let succeeded = outcome == RunState::Completed;
    let mut text = text.unwrap_or("it was cancelled").to_owned();
    super::runs::truncate(&mut text, MAX_CHILD_ANSWER);
    let output = if succeeded {
        format!("@{agent} answered:\n{text}")
    } else {
        format!("error: @{agent} did not finish: {text}")
    };
    let parent: RunId = parse_id(parent)?;
    if asked {
        if !succeeded {
            return finish(tx, parent, RunState::Failed, None, Some(&output));
        }
        let report = format!("@{agent} reported:\n{text}");
        tx.execute(
            "UPDATE tool_operations SET status = 'succeeded', outcome_json = ?2 WHERE id = ?1",
            params![operation, serde_json::to_string(&output)?],
        )?;
        let session = parse_id(session)?;
        append(
            tx,
            session,
            parent,
            &Message::new(Role::User, request),
            None,
        )?;
        let answer = Message::new(Role::Assistant, report.clone());
        append(tx, session, parent, &answer, None)?;
        unblock(tx, parent)?;
        let task: String = tx.query_row(
            "SELECT id FROM tasks WHERE run_id = ?1",
            [parent.to_string()],
            |row| row.get(0),
        )?;
        set_task(tx, parse_id(task)?, TaskState::Running)?;
        experience(tx, parent, &report)?;
        learn::enqueue(tx, parent, session)?;
        tx.execute(
            "INSERT OR REPLACE INTO task_checks
                 (run_id, place, command, ran_json, view_json, written)
             SELECT ?1, max(place, 1), command, ran_json, view_json, written FROM task_checks
             WHERE run_id = ?2 AND view_json IS NOT NULL ORDER BY place DESC LIMIT 1",
            params![parent.to_string(), run.to_string()],
        )?;
        return finish(tx, parent, RunState::Completed, Some(&report), None);
    }
    let output = super::origin::report(tx, run)? + &output;
    answer_call(tx, parent, &session, &operation, &call, succeeded, &output)?;
    unblock(tx, parent)
}

/// Records an operation's outcome together with the message the model will see.
pub(super) fn answer_call(
    tx: &Tx<'_>,
    run: RunId,
    session: &str,
    operation: &str,
    call: &str,
    succeeded: bool,
    output: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE tool_operations SET status = ?2, outcome_json = ?3 WHERE id = ?1",
        params![
            operation,
            if succeeded { "succeeded" } else { "failed" },
            serde_json::to_string(output)?
        ],
    )?;
    let message = Message {
        tool_call_id: Some(call.to_owned()),
        ..Message::new(Role::Tool, output)
    };
    append(tx, parse_id(session.to_owned())?, run, &message, None)
}

/// Returns a waiting run to the queue once nothing it waits for is left.
pub(super) fn unblock(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    if run_status(tx, run)? != RunState::Waiting || awaited(tx, run)? {
        return Ok(());
    }
    if super::parked::asked(tx, run)? {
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
