//! A task handing part of its work to another agent. The child is an ordinary run, so claiming,
//! recovery and cancellation need nothing special.

use super::{
    Database, Execution, MAX_PENDING_RUNS, RunConfig, StorageError, Tx,
    execution::{owned, pin_config, run_status, set_task},
    finish::unfinished_children,
};
use protocol::{
    AgentName, EventKind, MessageId, OperationId, RunId, SessionId, TaskId, TaskText,
    state::{AttemptState, RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};

/// A user's task may delegate, and what it delegates may delegate once more.
pub const MAX_DEPTH: u32 = 2;
pub const MAX_CHILDREN: u32 = 4;

impl Database {
    /// Other agents this run could hand work to: none that is already waiting on it, which
    /// would never finish, and none at all past the depth limit.
    pub fn delegates(&self, execution: &Execution) -> Result<Vec<AgentName>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "WITH RECURSIVE chain (run) AS (
                 SELECT ?1 UNION ALL
                 SELECT r.parent_run FROM runs r JOIN chain c ON r.id = c.run
                 WHERE r.parent_run IS NOT NULL),
             busy (agent) AS (
                 SELECT s.agent_id FROM chain c JOIN runs r ON r.id = c.run
                 JOIN sessions s ON s.id = r.session_id)
             SELECT a.name, (SELECT count(*) FROM chain) FROM agents a
             WHERE a.workspace_id = (SELECT workspace_id FROM agents
                                     WHERE id = (SELECT agent FROM busy LIMIT 1))
               AND a.status != 'disabled' AND a.id NOT IN (SELECT agent FROM busy)
             ORDER BY a.rowid",
        )?;
        let found = statement
            .query_map([execution.run.to_string()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, u32>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        found
            .into_iter()
            .filter(|(_, depth)| *depth <= MAX_DEPTH)
            .map(|(name, _)| {
                AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))
            })
            .collect()
    }

    /// Queues the child once, however often the same operation is retried. The inner error is a
    /// refusal the model is told about.
    pub fn delegate(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        agent: &str,
        task: &str,
    ) -> Result<Result<(), String>, StorageError> {
        let allowed = self.delegates(execution)?;
        let Some(agent) = allowed
            .into_iter()
            .find(|name| name.as_str().eq_ignore_ascii_case(agent))
        else {
            return Ok(Err(format!(
                "cannot delegate to `{agent}`: it is unknown, already waiting on this task, \
                 or delegation is nested too deeply"
            )));
        };
        let Ok(task) = TaskText::try_from(task.to_owned()) else {
            return Ok(Err("the delegated task is empty or too long".to_owned()));
        };
        self.write(|tx| {
            owned(tx, execution)?;
            let exists: Option<String> = tx
                .query_row(
                    "SELECT id FROM runs WHERE parent_operation = ?1",
                    [operation.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_some() {
                return Ok(Ok(()));
            }
            create_child(tx, execution, operation, &agent, &task)
        })
    }

    /// Releases the claim while the run waits for children or the user. `false` if nothing is
    /// left to wait for, so the execution should simply carry on.
    pub fn suspend(&mut self, execution: &Execution) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let asked: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM approvals
                 WHERE run_id = ?1 AND status = 'pending')",
                [execution.run.to_string()],
                |row| row.get(0),
            )?;
            let reason = if asked {
                WaitReason::Permission
            } else if !unfinished_children(tx, execution.run)?.is_empty() {
                WaitReason::Dependency
            } else {
                return Ok(false);
            };
            // The attempt ran as far as it could; resuming starts a new one.
            let ended = AttemptState::Running.transition(AttemptState::Succeeded)?;
            tx.execute(
                "UPDATE attempts SET status = ?2 WHERE id = ?1",
                params![execution.attempt.to_string(), ended.as_str()],
            )?;
            set_task(tx, execution.task, TaskState::Waiting(reason))?;
            tx.execute(
                "UPDATE tasks SET claimed_by = NULL, lease_until = NULL WHERE id = ?1",
                [execution.task.to_string()],
            )?;
            let waiting = run_status(tx, execution.run)?.transition(RunState::Waiting)?;
            tx.execute(
                "UPDATE runs SET status = ?2 WHERE id = ?1",
                params![execution.run.to_string(), waiting.as_str()],
            )?;
            tx.event(EventKind::RunWaiting { run: execution.run })?;
            Ok(true)
        })
    }
}

fn create_child(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
    agent: &AgentName,
    task: &TaskText,
) -> Result<Result<(), String>, StorageError> {
    let children: u32 = tx.query_row(
        "SELECT count(*) FROM runs c WHERE c.parent_run = ?1 AND NOT EXISTS (
             SELECT 1 FROM tool_operations o LEFT JOIN session_messages m
                 ON m.invocation_id = o.invocation_id AND m.superseded = 1
             WHERE o.id = c.parent_operation AND (o.superseded = 1 OR m.seq IS NOT NULL))",
        [execution.run.to_string()],
        |row| row.get(0),
    )?;
    if children >= MAX_CHILDREN {
        return Ok(Err(format!(
            "this task has already delegated {MAX_CHILDREN} times"
        )));
    }
    let (target, pending): (String, u32) = tx.query_row(
        "SELECT a.id, (SELECT count(*) FROM runs r JOIN sessions s ON s.id = r.session_id
             WHERE s.agent_id = a.id AND r.status IN ('queued', 'running', 'waiting'))
         FROM agents a WHERE a.name = ?2 AND a.workspace_id =
             (SELECT workspace_id FROM agents WHERE id =
                 (SELECT agent_id FROM sessions WHERE id = ?1))",
        params![execution.session.to_string(), agent.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if pending >= MAX_PENDING_RUNS {
        return Ok(Err(format!("@{agent} has too much unfinished work")));
    }
    let session = SessionId::new(tx.new_id());
    tx.execute(
        "INSERT INTO sessions (id, agent_id, created_at, delegated) VALUES (?1, ?2, ?3, 1)",
        params![session.to_string(), target, tx.now().0],
    )?;
    let run = RunId::new(tx.new_id());
    tx.execute(
        "INSERT INTO runs (id, session_id, request_id, status, created_at, input,
                           parent_run, parent_operation)
         VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7)",
        params![
            run.to_string(),
            session.to_string(),
            operation.to_string(),
            tx.now().0,
            task.as_str(),
            execution.run.to_string(),
            operation.to_string()
        ],
    )?;
    tx.execute(
        "INSERT INTO tasks (id, run_id, status, created_at) VALUES (?1, ?2, 'ready', ?3)",
        params![
            TaskId::new(tx.new_id()).to_string(),
            run.to_string(),
            tx.now().0
        ],
    )?;
    tx.execute(
        "INSERT INTO mailbox_messages (id, agent_id, body_json, enqueued_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            MessageId::new(tx.new_id()).to_string(),
            target,
            serde_json::json!({ "run_requested": run }).to_string(),
            tx.now().0
        ],
    )?;
    pin_config(tx, run)?;
    // The child uses its parent's model, so a switch in between cannot move the work.
    let pinned: String = tx.query_row(
        "SELECT config_json FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let mut config: RunConfig = serde_json::from_str(&pinned)?;
    config.model = execution.config.model.clone();
    config.model_version = execution.config.model_version;
    config.root = execution.config.root.clone();
    tx.execute(
        "UPDATE runs SET config_json = ?2 WHERE id = ?1",
        params![run.to_string(), serde_json::to_string(&config)?],
    )?;
    tx.event(EventKind::RunQueued { run })?;
    Ok(Ok(()))
}
