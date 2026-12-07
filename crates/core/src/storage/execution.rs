//! Authoritative writes made while a run executes. Each records one step atomically and is
//! refused once the attempt no longer owns the run.

use super::{Database, StorageError, Tx, parse_id};
use crate::model::{Message, ModelResponse, ToolCall};
use protocol::{
    AgentId, AgentName, AttemptId, EventKind, InvocationId, ModelSettings, OperationId, Role,
    RunId, SessionId, TaskId,
    state::{AgentState, AttemptState, InvocationState, OperationState, RunState, TaskState},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Executions of one run, counting restarts after a crash, before it is failed.
const MAX_ATTEMPTS: i64 = 5;

/// Everything resolved when a run first starts; later changes do not affect it.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunConfig {
    pub model: ModelSettings,
    pub model_version: u32,
    pub root: PathBuf,
    pub agent: AgentName,
    pub purpose: String,
    pub agent_config_version: u32,
}

/// One owned execution of a run.
#[derive(Clone, Debug)]
pub struct Execution {
    pub run: RunId,
    pub session: SessionId,
    pub task: TaskId,
    pub attempt: AttemptId,
    pub config: RunConfig,
}

/// A transcript message and where it came from.
#[derive(Clone, Debug)]
pub struct Entry {
    pub run: RunId,
    /// Position in the session.
    pub seq: i64,
    pub message: Message,
    pub invocation: Option<InvocationId>,
}

#[derive(Clone, Copy, Debug)]
pub struct ToolRecord {
    pub id: OperationId,
    pub status: OperationState,
}

/// Consumption so far, for budget checks.
#[derive(Clone, Copy, Debug)]
pub struct Usage {
    pub steps: u32,
    pub tokens: u64,
    pub tool_failures: u32,
}

impl Database {
    /// Agents with queued or interrupted work, for startup recovery.
    pub fn agents_with_work(&mut self) -> Result<Vec<AgentId>, StorageError> {
        // Holding the data directory lock proves no earlier owner is still active.
        self.write(|tx| {
            tx.execute(
                "UPDATE agents SET status = 'ready' WHERE status = 'active'",
                [],
            )?;
            Ok(())
        })?;
        let mut statement = self.connection.prepare(
            "SELECT DISTINCT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id
             WHERE r.status IN ('queued', 'running')",
        )?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.into_iter().map(parse_id).collect()
    }

    /// Interrupted work first, then the oldest queued run.
    pub fn next_run(&self, agent: AgentId) -> Result<Option<RunId>, StorageError> {
        let next: Option<String> = self
            .connection
            .query_row(
                "SELECT r.id FROM runs r JOIN sessions s ON s.id = r.session_id
                 WHERE s.agent_id = ?1 AND r.status IN ('queued', 'running')
                 ORDER BY r.status = 'running' DESC, r.rowid LIMIT 1",
                [agent.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        next.map(parse_id).transpose()
    }

    /// Takes ownership of a queued or interrupted run. `None` if there is nothing to do.
    pub fn start(&mut self, run: RunId) -> Result<Option<Execution>, StorageError> {
        self.write(|tx| {
            let status = run_status(tx, run)?;
            if !matches!(status, RunState::Queued | RunState::Running) {
                return Ok(None);
            }
            let (session, agent, task, fence): (String, String, String, i64) = tx.query_row(
                "SELECT s.id, s.agent_id, t.id, t.fencing_token FROM runs r
                 JOIN sessions s ON s.id = r.session_id JOIN tasks t ON t.run_id = r.id
                 WHERE r.id = ?1",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
            let session: SessionId = parse_id(session)?;
            let task: TaskId = parse_id(task)?;

            if status == RunState::Queued {
                begin(tx, run, session, &agent)?;
            } else {
                abandon(tx, task)?;
                if fence >= MAX_ATTEMPTS {
                    let reason = "interrupted too many times; submit the task again";
                    finish(tx, run, RunState::Failed, None, Some(reason))?;
                    return Ok(None);
                }
                set_task(tx, task, TaskState::Ready)?;
                tx.event(EventKind::RunRecovered { run })?;
            }
            set_task(tx, task, TaskState::Running)?;
            set_agent(tx, &agent, AgentState::Active)?;

            let attempt = AttemptId::new(tx.new_id());
            tx.execute(
                "UPDATE tasks SET fencing_token = ?2 WHERE id = ?1",
                params![task.to_string(), fence + 1],
            )?;
            tx.execute(
                "INSERT INTO attempts VALUES (?1, ?2, ?3, 'running', ?4)",
                params![attempt.to_string(), task.to_string(), fence + 1, tx.now().0],
            )?;
            let config: String = tx.query_row(
                "SELECT config_json FROM runs WHERE id = ?1",
                [run.to_string()],
                |row| row.get(0),
            )?;
            Ok(Some(Execution {
                run,
                session,
                task,
                attempt,
                config: serde_json::from_str(&config)?,
            }))
        })
    }

    /// This run preceded by recent completed ones, oldest first. Older runs are not loaded once
    /// `max_bytes` is exceeded, so the cost does not grow with the length of the session.
    pub fn transcript(
        &self,
        execution: &Execution,
        max_bytes: usize,
    ) -> Result<Vec<Entry>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT m.run_id, m.role, m.content, m.tool_calls_json, m.tool_call_id, m.invocation_id,
                    m.seq
             FROM session_messages m JOIN runs r ON r.id = m.run_id
             WHERE m.session_id = ?1 AND (r.status = 'completed' OR r.id = ?2)
             ORDER BY m.seq DESC",
        )?;
        let mut rows = statement.query(params![
            execution.session.to_string(),
            execution.run.to_string()
        ])?;
        let mut entries: Vec<Entry> = Vec::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let run: RunId = parse_id(row.get(0)?)?;
            // Stop only between runs. The current run is the newest, so it is always whole.
            if bytes > max_bytes && entries.last().is_some_and(|e| e.run != run) {
                break;
            }
            let role: String = row.get(1)?;
            let calls: Option<String> = row.get(3)?;
            let invocation: Option<String> = row.get(5)?;
            let content: String = row.get(2)?;
            bytes += content.len() + calls.as_ref().map_or(0, String::len);
            entries.push(Entry {
                run,
                seq: row.get(6)?,
                message: Message {
                    role: Role::parse(&role).ok_or(StorageError::Value(role))?,
                    content,
                    tool_calls: calls
                        .map(|json| serde_json::from_str(&json))
                        .transpose()?
                        .unwrap_or_default(),
                    tool_call_id: row.get(4)?,
                },
                invocation: invocation.map(parse_id).transpose()?,
            });
        }
        entries.reverse();
        Ok(entries)
    }

    pub fn usage(&self, execution: &Execution) -> Result<Usage, StorageError> {
        let (steps, tokens): (u32, i64) = self.connection.query_row(
            "SELECT count(*), coalesce(sum(
                 coalesce(json_extract(i.response_json, '$.usage.input_tokens'), 0)
               + coalesce(json_extract(i.response_json, '$.usage.output_tokens'), 0)), 0)
             FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
             WHERE a.task_id = ?1 AND i.status = 'completed'",
            [execution.task.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let tool_failures = self.connection.query_row(
            "SELECT count(*) FROM tool_operations WHERE task_id = ?1 AND status = 'failed'",
            [execution.task.to_string()],
            |row| row.get(0),
        )?;
        Ok(Usage {
            steps,
            tokens: tokens.unsigned_abs(),
            tool_failures,
        })
    }

    /// How many times this exact call has been recorded in the run.
    pub fn repeats(&self, execution: &Execution, call: &ToolCall) -> Result<u32, StorageError> {
        Ok(self.connection.query_row(
            "SELECT count(*) FROM tool_operations
             WHERE task_id = ?1 AND tool = ?2 AND arguments_json = ?3",
            params![
                execution.task.to_string(),
                call.name,
                call.arguments.to_string()
            ],
            |row| row.get(0),
        )?)
    }

    pub fn begin_invocation(
        &mut self,
        execution: &Execution,
        request_json: &str,
    ) -> Result<InvocationId, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let id = InvocationId::new(tx.new_id());
            tx.execute(
                "INSERT INTO model_invocations VALUES (?1, ?2, 'intent', ?3, NULL, ?4)",
                params![
                    id.to_string(),
                    execution.attempt.to_string(),
                    request_json,
                    tx.now().0
                ],
            )?;
            Ok(id)
        })
    }

    pub fn fail_invocation(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let failed = InvocationState::Intent.transition(InvocationState::Failed)?;
            tx.execute(
                "UPDATE model_invocations SET status = ?2 WHERE id = ?1 AND status = 'intent'",
                params![invocation.to_string(), failed.as_str()],
            )?;
            Ok(())
        })
    }

    /// Records a response that requests tools, together with its session message.
    pub fn record_tool_turn(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            accept_response(tx, execution, invocation, response)
        })
    }

    /// Accepts the final answer: message, run, task, attempt and event commit together.
    pub fn complete(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            accept_response(tx, execution, invocation, response)?;
            finish(
                tx,
                execution.run,
                RunState::Completed,
                Some(&response.content),
                None,
            )
        })
    }

    /// Returns the existing record of this call, or persists its intent.
    pub fn begin_tool(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        call: &ToolCall,
    ) -> Result<ToolRecord, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, status FROM tool_operations
                     WHERE invocation_id = ?1 AND call_id = ?2",
                    params![invocation.to_string(), call.id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((id, status)) = existing {
                return Ok(ToolRecord {
                    id: parse_id(id)?,
                    status: OperationState::parse(&status).ok_or(StorageError::Value(status))?,
                });
            }
            let id = OperationId::new(tx.new_id());
            tx.execute(
                "INSERT INTO tool_operations
                 (id, task_id, tool, arguments_json, status, created_at, invocation_id, call_id)
                 VALUES (?1, ?2, ?3, ?4, 'intent', ?5, ?6, ?7)",
                params![
                    id.to_string(),
                    execution.task.to_string(),
                    call.name,
                    call.arguments.to_string(),
                    tx.now().0,
                    invocation.to_string(),
                    call.id
                ],
            )?;
            Ok(ToolRecord {
                id,
                status: OperationState::Intent,
            })
        })
    }

    /// Records a tool outcome together with the message the model will see.
    pub fn finish_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call_id: &str,
        succeeded: bool,
        output: &str,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let next = if succeeded {
                OperationState::Succeeded
            } else {
                OperationState::Failed
            };
            let next = OperationState::Intent.transition(next)?;
            let changed = tx.execute(
                "UPDATE tool_operations SET status = ?2, outcome_json = ?3
                 WHERE id = ?1 AND status = 'intent'",
                params![
                    operation.to_string(),
                    next.as_str(),
                    serde_json::to_string(output)?
                ],
            )?;
            if changed != 1 {
                return Err(StorageError::Superseded);
            }
            let message = Message {
                tool_call_id: Some(call_id.to_owned()),
                ..Message::new(Role::Tool, output)
            };
            append(tx, execution.session, execution.run, &message, None)
        })
    }

    /// Fails an unfinished run with a reason the user can act on.
    pub fn fail(&mut self, run: RunId, reason: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            if super::runs::is_terminal(run_status(tx, run)?) {
                return Ok(());
            }
            finish(tx, run, RunState::Failed, None, Some(reason))
        })
    }
}

fn owned(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let owned: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs r, attempts a
         WHERE r.id = ?1 AND a.id = ?2 AND r.status = 'running' AND a.status = 'running')",
        params![execution.run.to_string(), execution.attempt.to_string()],
        |row| row.get(0),
    )?;
    if owned {
        Ok(())
    } else {
        Err(StorageError::Superseded)
    }
}

fn run_status(tx: &Tx<'_>, run: RunId) -> Result<RunState, StorageError> {
    let status: String = tx.query_row(
        "SELECT status FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    RunState::parse(&status).ok_or(StorageError::Value(status))
}

/// Records the model, workspace and instructions the run will use.
pub(super) fn pin_config(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    let config = tx.query_row(
        "SELECT m.model_json, m.version, w.root, a.name, c.purpose, c.version
         FROM runs r JOIN sessions s ON s.id = r.session_id
         JOIN agents a ON a.id = s.agent_id
         JOIN workspaces w ON w.id = a.workspace_id
         JOIN workspace_models m ON m.workspace_id = w.id AND m.version =
             (SELECT max(version) FROM workspace_models WHERE workspace_id = w.id)
         JOIN agent_config_versions c ON c.agent_id = a.id AND c.version =
             (SELECT max(version) FROM agent_config_versions WHERE agent_id = a.id)
         WHERE r.id = ?1",
        [run.to_string()],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, u32>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, u32>(5)?,
            ))
        },
    )?;
    let (model, model_version, root, name, purpose, agent_config_version) = config;
    let config = RunConfig {
        model: serde_json::from_str(&model)?,
        model_version,
        root: root.into(),
        agent: AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))?,
        purpose,
        agent_config_version,
    };
    tx.execute(
        "UPDATE runs SET config_json = ?2 WHERE id = ?1",
        params![run.to_string(), serde_json::to_string(&config)?],
    )?;
    Ok(())
}

/// First start: consumes the mailbox message and records the user turn.
fn begin(tx: &Tx<'_>, run: RunId, session: SessionId, agent: &str) -> Result<(), StorageError> {
    let next = RunState::Queued.transition(RunState::Running)?;
    let (input, pinned): (String, bool) = tx.query_row(
        "SELECT input, config_json IS NOT NULL FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    // Runs queued by an earlier build were not pinned at submission.
    if !pinned {
        pin_config(tx, run)?;
    }
    tx.execute(
        "UPDATE runs SET status = ?2 WHERE id = ?1",
        params![run.to_string(), next.as_str()],
    )?;
    tx.execute(
        "UPDATE mailbox_messages SET consumed_at = ?3
         WHERE agent_id = ?1 AND consumed_at IS NULL
         AND json_extract(body_json, '$.run_requested') = ?2",
        params![agent, run.to_string(), tx.now().0],
    )?;
    append(tx, session, run, &Message::new(Role::User, input), None)?;
    tx.event(EventKind::RunStarted { run })?;
    Ok(())
}

/// Closes the records of an attempt that died. Tool intents stay open for effect-aware replay.
fn abandon(tx: &Tx<'_>, task: TaskId) -> Result<(), StorageError> {
    let abandoned = AttemptState::Running.transition(AttemptState::Abandoned)?;
    let interrupted = InvocationState::Intent.transition(InvocationState::Interrupted)?;
    tx.execute(
        "UPDATE model_invocations SET status = ?2 WHERE status = 'intent'
         AND attempt_id IN (SELECT id FROM attempts WHERE task_id = ?1)",
        params![task.to_string(), interrupted.as_str()],
    )?;
    tx.execute(
        "UPDATE attempts SET status = ?2 WHERE task_id = ?1 AND status = 'running'",
        params![task.to_string(), abandoned.as_str()],
    )?;
    Ok(())
}

fn set_task(tx: &Tx<'_>, task: TaskId, next: TaskState) -> Result<(), StorageError> {
    let current: String = tx.query_row(
        "SELECT status FROM tasks WHERE id = ?1",
        [task.to_string()],
        |row| row.get(0),
    )?;
    let current = match current.as_str() {
        "pending" => TaskState::Pending,
        "ready" => TaskState::Ready,
        "running" => TaskState::Running,
        "completed" => TaskState::Completed,
        "failed" => TaskState::Failed,
        "cancelled" => TaskState::Cancelled,
        "superseded" => TaskState::Superseded,
        _ => return Err(StorageError::Value(current)),
    };
    let next = current.transition(next)?;
    tx.execute(
        "UPDATE tasks SET status = ?2 WHERE id = ?1",
        params![task.to_string(), next.as_str()],
    )?;
    Ok(())
}

fn set_agent(tx: &Tx<'_>, agent: &str, next: AgentState) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE agents SET status = ?2 WHERE id = ?1 AND status != 'disabled'",
        params![agent, next.as_str()],
    )?;
    Ok(())
}

fn append(
    tx: &Tx<'_>,
    session: SessionId,
    run: RunId,
    message: &Message,
    invocation: Option<InvocationId>,
) -> Result<(), StorageError> {
    let calls = (!message.tool_calls.is_empty())
        .then(|| serde_json::to_string(&message.tool_calls))
        .transpose()?;
    tx.execute(
        "INSERT INTO session_messages
         (session_id, seq, run_id, role, content, created_at,
          tool_calls_json, tool_call_id, invocation_id)
         VALUES (?1, (SELECT coalesce(max(seq), 0) + 1 FROM session_messages
                      WHERE session_id = ?1), ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            session.to_string(),
            run.to_string(),
            message.role.as_str(),
            message.content,
            tx.now().0,
            calls,
            message.tool_call_id,
            invocation.map(|id| id.to_string())
        ],
    )?;
    Ok(())
}

fn accept_response(
    tx: &Tx<'_>,
    execution: &Execution,
    invocation: InvocationId,
    response: &ModelResponse,
) -> Result<(), StorageError> {
    let completed = InvocationState::Intent.transition(InvocationState::Completed)?;
    let changed = tx.execute(
        "UPDATE model_invocations SET status = ?2, response_json = ?3
         WHERE id = ?1 AND status = 'intent'",
        params![
            invocation.to_string(),
            completed.as_str(),
            serde_json::to_string(response)?
        ],
    )?;
    if changed != 1 {
        return Err(StorageError::Superseded);
    }
    let message = Message {
        tool_calls: response.tool_calls.clone(),
        ..Message::new(Role::Assistant, response.content.clone())
    };
    append(
        tx,
        execution.session,
        execution.run,
        &message,
        Some(invocation),
    )
}

/// Moves an unfinished run and everything under it to a terminal state.
pub(super) fn finish(
    tx: &Tx<'_>,
    run: RunId,
    outcome: RunState,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<(), StorageError> {
    let outcome = run_status(tx, run)?.transition(outcome)?;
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
        "UPDATE model_invocations SET status = 'interrupted' WHERE status = 'intent'
         AND attempt_id IN (SELECT id FROM attempts WHERE task_id = ?1)",
        [&task],
    )?;
    // Only pure and read-only tools exist, so an unfinished operation had no effect to reconcile.
    tx.execute(
        "UPDATE tool_operations SET status = 'failed' WHERE task_id = ?1 AND status = 'intent'",
        [&task],
    )?;
    tx.execute(
        "UPDATE attempts SET status = ?2 WHERE task_id = ?1 AND status = 'running'",
        params![task, attempt_state.as_str()],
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
    Ok(())
}
