//! Ownership of work. A claim holds a lease and a fencing token that only ever increases; every
//! write made by an execution is refused unless both are still current.

use super::{
    Database, Execution, StorageError, Tx,
    edits::ABOVE,
    execution::{begin, run_status, set_agent, set_task},
    finish::finish,
    parse_id,
};
use protocol::{
    AgentId, AttemptId, EventKind, RunId, SessionId, TaskId,
    state::{AgentState, AttemptState, InvocationState, RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};
use std::time::{Duration, UNIX_EPOCH};

/// How long a claim lasts without a heartbeat.
pub const LEASE: Duration = Duration::from_secs(60);
/// Executions of one run that may die in a row, with no reply recorded, before it is failed.
const MAX_RECOVERIES: u32 = 5;

/// What an agent should do next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    Idle,
    Run(RunId),
    /// An earlier owner's claim has not run out yet, or more reports are expected shortly.
    Leased(Duration),
}

fn lease_end(tx: &Tx<'_>) -> i64 {
    tx.now().0.saturating_add(LEASE.as_millis() as i64)
}

impl Database {
    /// On startup, holding the data directory lock proves every earlier owner is gone.
    pub fn recover(&mut self) -> Result<Vec<AgentId>, StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE tasks SET lease_until = 0 WHERE status = 'running'",
                [],
            )?;
            tx.execute(
                "UPDATE agents SET status = 'ready' WHERE status = 'active'",
                [],
            )?;
            Ok(())
        })?;
        self.agents_with_work()
    }

    /// Agents with work that can be claimed now or once a lease ends.
    pub fn agents_with_work(&self) -> Result<Vec<AgentId>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT DISTINCT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id
             WHERE r.status IN ('queued', 'running')",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.into_iter().map(parse_id).collect()
    }

    pub fn agents_resumed(&self) -> Result<Vec<AgentId>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT DISTINCT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN tasks t ON t.run_id = r.id
             WHERE r.status = 'running' AND t.status = 'ready' AND t.lease_until IS NULL
               AND s.delegated = 0
               AND NOT EXISTS (SELECT 1 FROM objectives o WHERE o.run_id = r.id AND o.listed)",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.into_iter().map(parse_id).collect()
    }

    pub fn next_run(&self, agent: AgentId) -> Result<Next, StorageError> {
        let found: Option<(String, String, Option<i64>)> = self
            .connection
            .query_row(
                "SELECT r.id, t.status, t.lease_until FROM runs r
                 JOIN sessions s ON s.id = r.session_id JOIN tasks t ON t.run_id = r.id
                 WHERE s.agent_id = ?1 AND r.status IN ('queued', 'running')
                 ORDER BY t.status = 'ready' AND coalesce(t.lease_until, 0) > ?2,
                     NOT (r.hurried OR EXISTS
                         (SELECT 1 FROM runs p WHERE p.id = r.parent_run AND p.hurried)),
                     t.status = 'ready' AND t.lease_until IS 0
                         AND EXISTS (SELECT 1 FROM objectives o WHERE o.run_id = r.id AND o.listed),
                     r.status = 'running' DESC, s.delegated DESC, r.rowid LIMIT 1",
                params![agent.to_string(), self.clock.now().0],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((run, task, lease)) = found else {
            return Ok(Next::Idle);
        };
        let left = lease.unwrap_or(0).saturating_sub(self.clock.now().0);
        Ok(
            if matches!(task.as_str(), "running" | "ready") && left > 0 {
                Next::Leased(Duration::from_millis(left.unsigned_abs()))
            } else {
                Next::Run(parse_id(run)?)
            },
        )
    }

    /// Takes ownership of a run in one transaction. `None` if it cannot be taken: someone else
    /// holds it, it is finished, or it now waits for the user.
    pub fn claim(&mut self, run: RunId) -> Result<Option<Execution>, StorageError> {
        self.write(|tx| {
            let status = run_status(tx, run)?;
            if !matches!(status, RunState::Queued | RunState::Running) {
                return Ok(None);
            }
            let (session, agent, task, task_status, lease, fence) = tx.query_row(
                "SELECT s.id, s.agent_id, t.id, t.status, t.lease_until, t.fencing_token
                 FROM runs r JOIN sessions s ON s.id = r.session_id
                 JOIN tasks t ON t.run_id = r.id WHERE r.id = ?1",
                [run.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<i64>>(4)?,
                        row.get::<_, i64>(5)?,
                    ))
                },
            )?;
            let session: SessionId = parse_id(session)?;
            let task: TaskId = parse_id(task)?;
            let died = task_status == "running";
            if died && lease.unwrap_or(0) > tx.now().0 {
                return Ok(None);
            }

            if status == RunState::Queued {
                begin(tx, run, session, &agent)?;
            }
            if died {
                abandon(tx, task)?;
                let deaths: u32 = tx.query_row(
                    "SELECT count(*) FROM attempts WHERE task_id = ?1 AND status = 'abandoned'
                     AND fencing_token > coalesce((SELECT max(a.fencing_token) FROM attempts a
                         JOIN model_invocations i ON i.attempt_id = a.id
                         WHERE a.task_id = ?1 AND i.status = 'completed'), 0)",
                    [task.to_string()],
                    |row| row.get(0),
                )?;
                if deaths >= MAX_RECOVERIES {
                    let reason = "interrupted too many times; submit the task again";
                    finish(tx, run, RunState::Failed, None, Some(reason))?;
                    return Ok(None);
                }
                set_task(tx, task, TaskState::Ready)?;
                tx.event(EventKind::RunRecovered { run })?;
                if hold_unknown_outcomes(tx, run, task)? {
                    return Ok(None);
                }
            }
            set_task(tx, task, TaskState::Running)?;
            set_agent(tx, &agent, AgentState::Active)?;

            let attempt = AttemptId::new(tx.new_id());
            let fence = fence + 1;
            tx.execute(
                "UPDATE tasks SET fencing_token = ?2, claimed_by = ?3, lease_until = ?4
                 WHERE id = ?1",
                params![task.to_string(), fence, attempt.to_string(), lease_end(tx)],
            )?;
            tx.execute(
                "INSERT INTO attempts (id, task_id, fencing_token, status, started_at)
                 VALUES (?1, ?2, ?3, 'running', ?4)",
                params![attempt.to_string(), task.to_string(), fence, tx.now().0],
            )?;
            let config: String = tx.query_row(
                "SELECT config_json FROM runs WHERE id = ?1",
                [run.to_string()],
                |row| row.get(0),
            )?;
            let began: i64 = tx.query_row(
                &format!(
                    "{ABOVE} SELECT min(r.created_at) FROM runs r JOIN above a ON a.id = r.id"
                ),
                [run.to_string()],
                |row| row.get(0),
            )?;
            Ok(Some(Execution {
                began: UNIX_EPOCH + Duration::from_millis(began.unsigned_abs()),
                run,
                session,
                task,
                attempt,
                fence,
                config: serde_json::from_str(&config)?,
            }))
        })
    }

    /// Extends a live claim. A claim that already ran out is never revived.
    pub fn heartbeat(&mut self, execution: &Execution) -> Result<bool, StorageError> {
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE tasks SET lease_until = ?4 WHERE id = ?1 AND fencing_token = ?2
                 AND status = 'running' AND lease_until > ?3",
                params![
                    execution.task.to_string(),
                    execution.fence,
                    tx.now().0,
                    lease_end(tx)
                ],
            )?;
            Ok(changed == 1)
        })
    }

    /// On a clean stop, hands back every claim so the stop does not count as a crash.
    pub fn release_claims(&mut self) -> Result<(), StorageError> {
        self.write(|tx| {
            let interrupted = InvocationState::Intent.transition(InvocationState::Interrupted)?;
            let released = AttemptState::Running.transition(AttemptState::Cancelled)?;
            tx.execute(
                "UPDATE model_invocations SET status = ?1 WHERE status = 'intent'",
                [interrupted.as_str()],
            )?;
            tx.execute(
                "UPDATE attempts SET status = ?1, ended_at = ?2 WHERE status = 'running'",
                params![released.as_str(), tx.now().0],
            )?;
            tx.execute(
                "UPDATE tasks SET status = 'ready', claimed_by = NULL, lease_until = NULL
                 WHERE status = 'running'",
                [],
            )?;
            Ok(())
        })
    }

    /// Marks an agent with nothing to do as resting. Its actor is about to be unloaded.
    pub fn rest(&mut self, agent: AgentId) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE agents SET status = 'resting' WHERE id = ?1 AND status = 'ready'
                 AND NOT EXISTS (SELECT 1 FROM runs r JOIN sessions s ON s.id = r.session_id
                     WHERE s.agent_id = ?1 AND r.status IN ('queued', 'running', 'waiting'))",
                [agent.to_string()],
            )?;
            Ok(())
        })
    }
}

/// Closes the records of an attempt that died.
fn abandon(tx: &Tx<'_>, task: TaskId) -> Result<(), StorageError> {
    let abandoned = AttemptState::Running.transition(AttemptState::Abandoned)?;
    let interrupted = InvocationState::Intent.transition(InvocationState::Interrupted)?;
    tx.execute(
        "UPDATE model_invocations SET status = ?2 WHERE status = 'intent'
         AND attempt_id IN (SELECT id FROM attempts WHERE task_id = ?1)",
        params![task.to_string(), interrupted.as_str()],
    )?;
    tx.execute(
        "UPDATE attempts SET status = ?2, ended_at = max(started_at, coalesce(
             (SELECT max(i.created_at) FROM model_invocations i WHERE i.attempt_id = attempts.id),
             started_at)) WHERE task_id = ?1 AND status = 'running'",
        params![task.to_string(), abandoned.as_str()],
    )?;
    Ok(())
}

/// An external action with no recorded outcome may already have happened. It is never repeated;
/// the user says what became of it. Returns whether the task now waits for that.
fn hold_unknown_outcomes(tx: &Tx<'_>, run: RunId, task: TaskId) -> Result<bool, StorageError> {
    let held = tx.execute(
        "INSERT INTO approvals (operation_id, run_id, kind, status, created_at)
         SELECT id, ?2, 'outcome', 'pending', ?3 FROM tool_operations
         WHERE task_id = ?1 AND status = 'intent' AND effect = 'external'
         ON CONFLICT (operation_id) DO UPDATE SET kind = excluded.kind,
             status = excluded.status, created_at = excluded.created_at",
        params![task.to_string(), run.to_string(), tx.now().0],
    )?;
    if held == 0 {
        return Ok(false);
    }
    tx.execute(
        "UPDATE tool_operations SET status = 'needs_resolution'
         WHERE task_id = ?1 AND status = 'intent' AND effect = 'external'",
        [task.to_string()],
    )?;
    // The task is `ready` here; waiting is only reachable from `running`.
    set_task(tx, task, TaskState::Running)?;
    set_task(tx, task, TaskState::Waiting(WaitReason::Input))?;
    let waiting = run_status(tx, run)?.transition(RunState::Waiting)?;
    tx.execute(
        "UPDATE runs SET status = ?2 WHERE id = ?1",
        params![run.to_string(), waiting.as_str()],
    )?;
    tx.event(EventKind::RunWaiting { run })?;
    Ok(true)
}
