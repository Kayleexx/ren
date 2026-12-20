//! Authoritative writes made while a run executes. Each records one step atomically and is
//! refused once the attempt no longer owns the run.

use super::{
    Database, StorageError, Tx,
    finish::finish,
    freshness::{self, Boundary, Redo, Verdict},
    learn, parse_id,
    policy::{Authorization, authorize_in, enforce_in},
    progress,
    recall::experience,
};
use crate::{
    model::{Message, ModelResponse, ToolCall},
    tool::Effect,
};
use protocol::{
    AgentName, AttemptId, EventKind, InvocationId, ModelSettings, OperationId, Role, RunId,
    SessionId, TaskId,
    state::{AgentState, InvocationState, OperationState, RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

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
    /// Only the newest claim of a task has the current token.
    pub fence: i64,
    pub config: RunConfig,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Committed {
    Accepted,
    Outdated(&'static str),
    Ended,
    Continue,
}

/// A transcript message and where it came from.
#[derive(Clone, Debug)]
pub struct Entry {
    pub run: RunId,
    /// Position in the session.
    pub seq: i64,
    pub message: Message,
    pub invocation: Option<InvocationId>,
    pub tokens: Option<usize>,
}

#[derive(Clone, Copy, Debug)]
pub struct ToolRecord {
    pub id: OperationId,
    pub status: OperationState,
}

pub const EXCESS_CALLS: &str = "too many tool calls";

#[derive(Clone, Debug)]
pub struct ToolRequest {
    pub call: ToolCall,
    pub tool: Option<&'static str>,
    pub effect: Effect,
    pub refusal: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Run(OperationId),
    Refused,
    Asked,
    Outdated(&'static str),
    Revoked,
    Repeated,
}

/// Consumption so far, for budget checks.
#[derive(Clone, Debug)]
pub struct Usage {
    pub tool_failures: u32,
    pub failing_turns: u32,
    pub stall: Option<String>,
}

impl Database {
    pub fn latest_turn(&self, execution: &Execution) -> Result<Vec<Entry>, StorageError> {
        let mut entries = entries(
            &self.connection,
            "SELECT m.run_id, m.role, m.content, m.tool_calls_json, m.tool_call_id,
                 m.invocation_id, m.seq, m.tokens
             FROM session_messages m
             WHERE m.session_id = ?1 AND m.run_id = ?2 AND m.superseded = 0
               AND m.seq >= coalesce((SELECT max(l.seq) FROM session_messages l
                   WHERE l.session_id = ?1 AND l.run_id = ?2 AND l.superseded = 0
                     AND l.role = 'assistant'), 0)
             ORDER BY m.seq",
            execution,
        )?;
        in_call_order(&mut entries);
        Ok(entries)
    }

    pub fn transcript(
        &self,
        execution: &Execution,
        max_bytes: usize,
    ) -> Result<Vec<Entry>, StorageError> {
        transcript(&self.connection, execution, max_bytes)
    }

    pub fn usage(&self, execution: &Execution) -> Result<Usage, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "WITH turns AS (
                 SELECT m.invocation_id AS id FROM session_messages m
                 WHERE m.session_id = ?3 AND +m.run_id = ?4 AND m.role = 'assistant'
                   AND m.superseded = 0 AND m.invocation_id IS NOT NULL
                 ORDER BY m.seq DESC LIMIT ?2)
             SELECT
                 (SELECT count(*) FROM tool_operations o
                  WHERE o.invocation_id = t.id AND o.status = 'succeeded' AND o.superseded = 0
                    AND NOT EXISTS (
                        SELECT 1 FROM tool_operations p
                        WHERE p.task_id = o.task_id AND p.status = 'succeeded'
                          AND p.superseded = 0 AND p.rowid < o.rowid
                          AND length(p.outcome_json) = length(o.outcome_json)
                          AND substr(p.outcome_json, 1, 160) = substr(o.outcome_json, 1, 160)
                          AND p.outcome_json = o.outcome_json)),
                 (SELECT count(*) FROM tool_operations o
                  WHERE o.invocation_id = t.id AND o.superseded = 0),
                 coalesce((SELECT group_concat(m.content, ' ') FROM session_messages m
                  WHERE m.invocation_id = t.id AND m.role = 'assistant' AND m.superseded = 0), '')
             FROM turns t",
        )?;
        let turns = statement
            .query_map(
                params![
                    execution.task.to_string(),
                    progress::LOOKBACK,
                    execution.session.to_string(),
                    execution.run.to_string()
                ],
                |row| {
                    Ok(progress::Turn {
                        new_results: row.get(0)?,
                        calls: row.get(1)?,
                        text: row.get(2)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        let stall = progress::stalled(&turns);
        let tool_failures = self.connection.query_row(
            "SELECT count(*) FROM tool_operations WHERE task_id = ?1 AND status = 'failed'
             AND instr(coalesce(outcome_json, ''), ?2) != 2",
            params![execution.task.to_string(), format!("error: {EXCESS_CALLS}")],
            |row| row.get(0),
        )?;
        let failing_turns = self.connection.query_row(
            "SELECT count(DISTINCT invocation_id) FROM tool_operations
             WHERE task_id = ?1 AND status = 'failed'",
            [execution.task.to_string()],
            |row| row.get(0),
        )?;
        Ok(Usage {
            tool_failures,
            failing_turns,
            stall,
        })
    }

    pub fn fail_invocation(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        usage: Option<crate::model::Usage>,
        uncertain: bool,
    ) -> Result<(), StorageError> {
        let spent = usage
            .map(|usage| serde_json::to_string(&usage))
            .transpose()?;
        self.write(|tx| {
            owned(tx, execution)?;
            let failed = InvocationState::Intent.transition(InvocationState::Failed)?;
            tx.execute(
                "UPDATE model_invocations SET status = ?2, request_json =
                     CASE WHEN ?3 IS NULL THEN request_json
                     ELSE json_set(request_json, '$.rejected', json(?3)) END,
                     reserved = CASE WHEN ?4 THEN reserved ELSE 0 END
                 WHERE id = ?1 AND status = 'intent'",
                params![
                    invocation.to_string(),
                    failed.as_str(),
                    spent,
                    uncertain && spent.is_none()
                ],
            )?;
            if spent.is_some() {
                super::budget::charge(tx, &invocation.to_string())?;
            }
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
    ) -> Result<Committed, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if enforce_in(tx, execution.run)? {
                return Ok(Committed::Ended);
            }
            let redo = match freshness::assess(tx, execution.run)? {
                Verdict::Fresh => None,
                Verdict::Added(_) => Some(Redo {
                    reason: "a new rule or decision arrived",
                    boundary: Boundary::Start,
                    changed: Vec::new(),
                }),
                Verdict::Redo(redo) => Some(redo),
            };
            if let Some(redo) = redo {
                record_response(tx, invocation, response)?;
                freshness::rewind(tx, execution.run, &redo, Some(invocation))?;
                return Ok(Committed::Outdated(redo.reason));
            }
            if super::objective::asynchronous(tx, execution.run)?
                && !super::finish::unfinished_children(tx, execution.run)?.is_empty()
            {
                accept_response(tx, execution, invocation, response)?;
                super::delegate::park(tx, execution, WaitReason::Dependency)?;
                return Ok(Committed::Ended);
            }
            if super::objective::coordinator(tx, execution.run)?
                && (super::objective::outstanding(tx, execution.run)?
                    || super::objective::review_pending(tx, execution)?)
            {
                accept_response(tx, execution, invocation, response)?;
                return Ok(Committed::Continue);
            }
            accept_response(tx, execution, invocation, response)?;
            experience(tx, execution.run, &response.content)?;
            learn::enqueue(tx, execution.run, execution.session)?;
            finish(
                tx,
                execution.run,
                RunState::Completed,
                Some(&response.content),
                None,
            )?;
            Ok(Committed::Accepted)
        })
    }

    /// Returns the existing record of this call, or persists its intent.
    pub fn begin_tool(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        call: &ToolCall,
        effect: Effect,
    ) -> Result<ToolRecord, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            record_intent(tx, execution, invocation, call, effect)
        })
    }

    pub fn admit(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        requests: Vec<ToolRequest>,
        max_repeats: u32,
    ) -> Result<Vec<Gate>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let mut gates = Vec::with_capacity(requests.len());
            for request in requests {
                let record =
                    record_intent(tx, execution, invocation, &request.call, request.effect)?;
                if record.status != OperationState::Intent {
                    return Err(StorageError::Superseded);
                }
                let gate = if let Some(refusal) = request.refusal {
                    refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                    Gate::Refused
                } else if repeats(tx, execution, &request.call)? > max_repeats {
                    Gate::Repeated
                } else if let Some(tool) = request.tool {
                    match authorize_in(tx, execution, record.id, tool)? {
                        Authorization::Allowed => Gate::Run(record.id),
                        Authorization::Asked => Gate::Asked,
                        Authorization::Outdated(reason) => Gate::Outdated(reason),
                        Authorization::Revoked => Gate::Revoked,
                        Authorization::Denied => {
                            let refusal = format!("this agent is not allowed to use {tool}");
                            refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                            Gate::Refused
                        }
                    }
                } else {
                    Gate::Run(record.id)
                };
                gates.push(gate);
                if matches!(gate, Gate::Outdated(_) | Gate::Revoked | Gate::Repeated) {
                    break;
                }
            }
            Ok(gates)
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
            settle_tool(tx, execution, operation, call_id, succeeded, output)
        })
    }

    /// Ends the run with a reason the user can act on, if this execution still owns it.
    pub fn fail(&mut self, execution: &Execution, reason: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            finish(tx, execution.run, RunState::Failed, None, Some(reason))
        })
    }
}

fn record_intent(
    tx: &Tx<'_>,
    execution: &Execution,
    invocation: InvocationId,
    call: &ToolCall,
    effect: Effect,
) -> Result<ToolRecord, StorageError> {
    let existing: Option<(String, String)> = tx
        .query_row(
            "SELECT id, status FROM tool_operations
             WHERE invocation_id = ?1 AND call_id = ?2 AND superseded = 0",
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
         (id, task_id, tool, arguments_json, status, created_at, invocation_id, call_id,
          effect)
         VALUES (?1, ?2, ?3, ?4, 'intent', ?5, ?6, ?7, ?8)",
        params![
            id.to_string(),
            execution.task.to_string(),
            call.name,
            call.arguments.to_string(),
            tx.now().0,
            invocation.to_string(),
            call.id,
            effect.as_str()
        ],
    )?;
    tx.execute(
        "INSERT INTO approvals SELECT ?1, run_id, kind, status, created_at FROM approvals
         WHERE kind = 'permission' AND status = 'allowed' AND operation_id = (
             SELECT id FROM tool_operations WHERE invocation_id = ?2 AND call_id = ?3
                 AND superseded = 1 ORDER BY rowid DESC LIMIT 1)",
        params![id.to_string(), invocation.to_string(), call.id],
    )?;
    Ok(ToolRecord {
        id,
        status: OperationState::Intent,
    })
}

/// How many times this exact call has been recorded in the run.
fn repeats(tx: &Tx<'_>, execution: &Execution, call: &ToolCall) -> Result<u32, StorageError> {
    Ok(tx.query_row(
        "SELECT count(*) FROM tool_operations o
         WHERE o.task_id = ?1 AND o.tool = ?2 AND substr(o.arguments_json, 1, 160) = substr(?3, 1, 160)
         AND o.arguments_json = ?3 AND o.superseded = 0 AND NOT EXISTS (SELECT 1 FROM session_messages m
             WHERE m.invocation_id = o.invocation_id AND m.superseded = 1)",
        params![
            execution.task.to_string(),
            call.name,
            call.arguments.to_string()
        ],
        |row| row.get(0),
    )?)
}

fn settle_tool(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
    call_id: &str,
    succeeded: bool,
    output: &str,
) -> Result<(), StorageError> {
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
}

fn refuse(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
    call_id: &str,
    reason: &str,
) -> Result<(), StorageError> {
    let output = format!("error: {reason}");
    settle_tool(tx, execution, operation, call_id, false, &output)
}

/// Refuses a write unless the run is running under this very claim and its lease is current.
pub(super) fn owned(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let owned: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs r JOIN tasks t ON t.run_id = r.id
         WHERE r.id = ?1 AND r.status = 'running' AND t.status = 'running'
           AND t.claimed_by = ?2 AND t.fencing_token = ?3 AND t.lease_until > ?4)",
        params![
            execution.run.to_string(),
            execution.attempt.to_string(),
            execution.fence,
            tx.now().0
        ],
        |row| row.get(0),
    )?;
    if owned {
        Ok(())
    } else {
        Err(StorageError::Superseded)
    }
}

pub(super) fn run_status(tx: &Tx<'_>, run: RunId) -> Result<RunState, StorageError> {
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
pub(super) fn begin(
    tx: &Tx<'_>,
    run: RunId,
    session: SessionId,
    agent: &str,
) -> Result<(), StorageError> {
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

pub(super) fn set_task(tx: &Tx<'_>, task: TaskId, next: TaskState) -> Result<(), StorageError> {
    let (status, reason): (String, Option<String>) = tx.query_row(
        "SELECT status, wait_reason FROM tasks WHERE id = ?1",
        [task.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let waiting = || {
        let reason = WaitReason::ALL
            .iter()
            .find(|r| Some(r.as_str()) == reason.as_deref());
        reason.map(|r| TaskState::Waiting(*r))
    };
    let current = match status.as_str() {
        "pending" => Some(TaskState::Pending),
        "ready" => Some(TaskState::Ready),
        "running" => Some(TaskState::Running),
        "waiting" => waiting(),
        "completed" => Some(TaskState::Completed),
        "failed" => Some(TaskState::Failed),
        "cancelled" => Some(TaskState::Cancelled),
        "superseded" => Some(TaskState::Superseded),
        _ => None,
    };
    let next = current
        .ok_or(StorageError::Value(status))?
        .transition(next)?;
    tx.execute(
        "UPDATE tasks SET status = ?2, wait_reason = ?3 WHERE id = ?1",
        params![
            task.to_string(),
            next.as_str(),
            next.wait_reason().map(WaitReason::as_str)
        ],
    )?;
    Ok(())
}

pub(super) fn set_agent(tx: &Tx<'_>, agent: &str, next: AgentState) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE agents SET status = ?2 WHERE id = ?1 AND status != 'disabled'",
        params![agent, next.as_str()],
    )?;
    Ok(())
}

pub(super) fn append(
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
          tool_calls_json, tool_call_id, invocation_id, tokens)
         VALUES (?1, (SELECT coalesce(max(seq), 0) + 1 FROM session_messages
                      WHERE session_id = ?1), ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            session.to_string(),
            run.to_string(),
            message.role.as_str(),
            message.content,
            tx.now().0,
            calls,
            message.tool_call_id,
            invocation.map(|id| id.to_string()),
            crate::context::message_tokens(message) as i64
        ],
    )?;
    Ok(())
}

pub(super) fn record_response(
    tx: &Tx<'_>,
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
    super::budget::charge(tx, &invocation.to_string())
}

fn accept_response(
    tx: &Tx<'_>,
    execution: &Execution,
    invocation: InvocationId,
    response: &ModelResponse,
) -> Result<(), StorageError> {
    record_response(tx, invocation, response)?;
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

pub(super) fn transcript(
    connection: &rusqlite::Connection,
    execution: &Execution,
    max_bytes: usize,
) -> Result<Vec<Entry>, StorageError> {
    let mut statement = connection.prepare(
        "SELECT m.run_id, m.role, CASE WHEN r.outdated AND m.role = 'assistant' THEN
                    '[outdated: information behind this answer has changed]' || char(10)
                    ELSE '' END || m.content,
                m.tool_calls_json, m.tool_call_id, m.invocation_id, m.seq, m.tokens
         FROM session_messages m JOIN runs r ON r.id = m.run_id
         WHERE m.session_id = ?1 AND m.superseded = 0
           AND (r.status = 'completed' AND r.withheld = 0 OR r.id = ?2)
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
            tokens: row
                .get::<_, Option<i64>>(7)?
                .filter(|_| run == execution.run)
                .map(|t| t.unsigned_abs() as usize),
        });
    }
    entries.reverse();
    in_call_order(&mut entries);
    Ok(entries)
}

fn entries(
    connection: &rusqlite::Connection,
    sql: &str,
    execution: &Execution,
) -> Result<Vec<Entry>, StorageError> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(
        params![execution.session.to_string(), execution.run.to_string()],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<i64>>(7)?,
            ))
        },
    )?;
    let mut entries = Vec::new();
    for row in rows {
        let (run, role, content, calls, tool_call_id, invocation, seq, tokens) = row?;
        entries.push(Entry {
            run: parse_id(run)?,
            seq,
            message: Message {
                role: Role::parse(&role).ok_or(StorageError::Value(role))?,
                content,
                tool_calls: calls
                    .map(|json| serde_json::from_str(&json))
                    .transpose()?
                    .unwrap_or_default(),
                tool_call_id,
            },
            invocation: invocation.map(parse_id).transpose()?,
            tokens: tokens.map(|t| t.unsigned_abs() as usize),
        });
    }
    Ok(entries)
}

fn in_call_order(entries: &mut [Entry]) {
    let mut rest = entries;
    while let Some((turn, after)) = rest.split_first_mut() {
        let results = after
            .iter()
            .take_while(|e| e.message.role == Role::Tool && e.run == turn.run)
            .count();
        let (results, after) = after.split_at_mut(results);
        let asked = &turn.message.tool_calls;
        results.sort_by_key(|result| {
            asked
                .iter()
                .position(|call| Some(&call.id) == result.message.tool_call_id.as_ref())
        });
        rest = after;
    }
}
