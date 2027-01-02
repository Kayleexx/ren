//! Authoritative writes made while a run executes. Each records one step atomically and is
//! refused once the attempt no longer owns the run.

use super::recover::REFUSED;
use super::{
    Database, StorageError, Tx,
    finish::finish,
    freshness::{self, Boundary, Redo, Verdict},
    learn, parked, parse_id,
    policy::{Authorization, authorize_in, enforce_in},
    progress,
    recall::experience,
};
use crate::{
    model::{Message, ModelResponse, ToolCall},
    tool::{Effect, Staged, Tool},
};
use protocol::{
    AgentName, AttemptId, EventKind, InvocationId, ModelSettings, OperationId, Role, RunId,
    SessionId, TaskId,
    state::{AgentState, InvocationState, OperationState, RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::SystemTime};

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
    pub began: SystemTime,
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
    pub shortened: bool,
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
    pub edit: Option<Box<Staged>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Run(OperationId),
    Refused,
    Asked,
    Outdated(&'static str),
    Revoked,
}

impl Database {
    pub fn stall(&mut self, execution: &Execution) -> Result<Option<String>, StorageError> {
        self.write(|tx| {
            if super::objective::undelivered(tx, execution.run)? {
                return Ok(None);
            }
            let mut statement = tx.prepare_cached(&format!(
                "WITH recent AS (
                 SELECT m.invocation_id AS id, m.seq AS seq, m.content AS text
                 FROM session_messages m
                 WHERE m.session_id = ?3 AND +m.run_id = ?4 AND m.role = 'assistant'
                   AND m.superseded = 0 AND m.invocation_id IS NOT NULL
                   AND m.seq > coalesce((SELECT resumed FROM objectives WHERE run_id = ?4), 0)
                   AND (NOT EXISTS (SELECT 1 FROM tool_operations i
                           WHERE i.invocation_id = m.invocation_id)
                       OR EXISTS (SELECT 1 FROM tool_operations i
                           WHERE i.invocation_id = m.invocation_id AND (i.status != 'failed'
                               OR i.tool NOT IN ('progress', 'note_decision', 'remember'))))
                 ORDER BY m.seq DESC LIMIT ?2),
             turns AS (SELECT id, seq, text,
                 lag(seq, 1, 9223372036854775807) OVER (ORDER BY seq DESC) AS until FROM recent)
             SELECT
                 (SELECT count(*) FROM tool_operations o
                  WHERE o.invocation_id = t.id AND o.status = 'succeeded' AND o.superseded = 0
                    AND 2 > (
                        SELECT coalesce(sum(e.weight), 0) FROM (
                        SELECT CASE WHEN p.folded > 0 THEN 1 ELSE 2 END AS weight
                        FROM tool_operations p
                        WHERE p.task_id = ?1 AND p.status = 'succeeded'
                          AND p.superseded = 0 AND p.rowid < o.rowid
                          AND length(p.outcome_json) = length(o.outcome_json)
                          AND substr(p.outcome_json, 1, 160) = substr(o.outcome_json, 1, 160)
                          AND p.outcome_json = o.outcome_json LIMIT 2) e))
                 + (SELECT count(*) FROM runs c WHERE c.parent_run = ?4
                    AND c.delivered > t.seq AND c.delivered < t.until),
                 (SELECT count(*) FROM tool_operations o
                  WHERE o.invocation_id = t.id AND o.superseded = 0),
                 (SELECT count(*) FROM tool_operations o
                  WHERE o.invocation_id = t.id AND o.superseded = 0 AND o.status = 'failed'
                    AND instr(coalesce(o.outcome_json, ''), ?5) != 2 AND {REFUSED}),
                 t.text,
                 t.seq
             FROM turns t ORDER BY t.seq DESC"
            ))?;
            let turns = statement
                .query_map(
                    params![
                        execution.task.to_string(),
                        progress::LOOKBACK,
                        execution.session.to_string(),
                        execution.run.to_string(),
                        format!("error: {EXCESS_CALLS}")
                    ],
                    |row| {
                        let turn = progress::Turn {
                            new_results: row.get(0)?,
                            calls: row.get(1)?,
                            failures: row.get(2)?,
                            text: row.get(3)?,
                        };
                        Ok((turn, row.get::<_, i64>(4)?))
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;
            let counted = turns.first().map_or(0, |(_, seq)| *seq);
            let fumbled: u32 = tx.query_row(
                "SELECT count(*) FROM session_messages
                 WHERE session_id = ?1 AND +run_id = ?2 AND role = 'assistant'
                   AND superseded = 0 AND invocation_id IS NOT NULL
                   AND seq > max(?3,
                       coalesce((SELECT resumed FROM objectives WHERE run_id = ?2), 0))",
                params![
                    execution.session.to_string(),
                    execution.run.to_string(),
                    counted
                ],
                |row| row.get(0),
            )?;
            let turns: Vec<_> = turns.into_iter().map(|(turn, _)| turn).collect();
            Ok(progress::fumbled(fumbled).or_else(|| progress::stalled(&turns)))
        })
    }

    pub fn background(&mut self, execution: &Execution) -> Result<bool, StorageError> {
        self.write(|tx| {
            let root = super::budget::root_of(tx, execution.run)?;
            super::objective::listed(tx, root)
        })
    }

    pub fn fail_invocation(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        usage: Option<crate::model::Usage>,
        uncertain: bool,
        reason: &str,
    ) -> Result<(), StorageError> {
        let why: String = reason.chars().take(300).collect();
        let spent = usage
            .map(|usage| serde_json::to_string(&usage))
            .transpose()?;
        self.write(|tx| {
            owned(tx, execution)?;
            let failed = InvocationState::Intent.transition(InvocationState::Failed)?;
            tx.execute(
                "UPDATE model_invocations SET status = ?2, request_json = json_set(
                     CASE WHEN ?3 IS NULL THEN request_json
                     ELSE json_set(request_json, '$.rejected', json(?3)) END, '$.failure', ?5),
                     reserved = CASE WHEN ?4 THEN reserved ELSE 0 END
                 WHERE id = ?1 AND status = 'intent'",
                params![
                    invocation.to_string(),
                    failed.as_str(),
                    spent,
                    uncertain && spent.is_none(),
                    why
                ],
            )?;
            if spent.is_some() {
                super::budget::charge(tx, &invocation.to_string())?;
            }
            Ok(())
        })
    }

    pub fn distinct_ids(
        &mut self,
        execution: &Execution,
        mut ids: Vec<String>,
    ) -> Result<Vec<String>, StorageError> {
        self.write(|tx| {
            let root = super::budget::root_of(tx, execution.run)?.to_string();
            let mut used = tx.prepare_cached(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT EXISTS (SELECT 1 FROM tree CROSS JOIN tasks t ON t.run_id = tree.id
                     CROSS JOIN tool_operations o ON o.task_id = t.id AND o.call_id = ?2 AND o.superseded = 0)",
            )?;
            for index in 0..ids.len() {
                let taken = ids[..index].contains(&ids[index])
                    || used.query_row(params![root, ids[index]], |row| row.get(0))?;
                if taken || ids[index].is_empty() {
                    let id = tx.new_id().simple().to_string();
                    ids[index] = format!("c{}", &id[id.len() - 10..]);
                }
            }
            Ok(ids)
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
            let mut noted = false;
            let redo = match freshness::assess(tx, execution.run)? {
                Verdict::Fresh => None,
                Verdict::Noted(_) => {
                    noted = true;
                    None
                }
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
            if let Some(held) = parked::at_the_end(tx, execution, invocation, response)? {
                return Ok(if held {
                    Committed::Ended
                } else {
                    Committed::Continue
                });
            }
            if !super::finish::unfinished_children(tx, execution.run)?.is_empty() {
                accept_response(tx, execution, invocation, response)?;
                super::delegate::park(tx, execution, WaitReason::Dependency)?;
                return Ok(Committed::Ended);
            }
            if super::objective::undelivered(tx, execution.run)? {
                accept_response(tx, execution, invocation, response)?;
                return Ok(Committed::Continue);
            }
            if super::objective::coordinator(tx, execution.run)?
                && (super::objective::ask_parts(tx, execution.run)?
                    || noted
                    || super::objective::outdated(tx, execution.run, &invocation.to_string())?
                    || super::objective::outstanding(tx, execution.run)?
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
    #[cfg(test)]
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
                if let Some(edit) = &request.edit {
                    super::edits::propose(tx, execution.run, record.id, edit)?;
                }
                let gate = if let Some(refusal) = request.refusal {
                    refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                    Gate::Refused
                } else if repeats(tx, execution, &request.call)? > max_repeats {
                    let refusal = format!(
                        "this exact call was already made {max_repeats} times in this task; use \
                         what it returned or take a different step"
                    );
                    refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                    Gate::Refused
                } else if matches!(request.tool, Some("progress" | "stop_helper"))
                    && !super::objective::coordinator(tx, execution.run)?
                {
                    let refusal = format!("{} is only for a goal", request.call.name);
                    refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                    Gate::Refused
                } else if let Some(tool) = request.tool {
                    match authorize_in(tx, execution, record.id, tool)? {
                        Authorization::Allowed => Gate::Run(record.id),
                        Authorization::Asked => Gate::Asked,
                        Authorization::Parked => {
                            refuse(tx, execution, record.id, &request.call.id, parked::ASKED)?;
                            Gate::Asked
                        }
                        Authorization::Declined => {
                            refuse(tx, execution, record.id, &request.call.id, parked::REFUSED)?;
                            Gate::Refused
                        }
                        Authorization::Outdated(reason) => Gate::Outdated(reason),
                        Authorization::Revoked => Gate::Revoked,
                        Authorization::Denied => {
                            let edits = Tool::named(tool).is_some_and(Tool::edits);
                            let refusal = match super::folders::wanted(tx, &record.id.to_string())?
                            {
                                _ if edits => super::edits::closed(tx, execution.run)?
                                    .unwrap_or("this agent is not allowed to change files")
                                    .to_owned(),
                                Some(place) => {
                                    format!("this agent is not allowed to read {}", place.target)
                                }
                                None => format!("this agent is not allowed to use {tool}"),
                            };
                            refuse(tx, execution, record.id, &request.call.id, &refusal)?;
                            Gate::Refused
                        }
                    }
                } else {
                    Gate::Run(record.id)
                };
                gates.push(gate);
                if matches!(gate, Gate::Outdated(_) | Gate::Revoked) {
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

    pub fn finish_tools(
        &mut self,
        execution: &Execution,
        finished: &[(OperationId, String, bool, String)],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            for (operation, call_id, succeeded, output) in finished {
                settle_tool(tx, execution, *operation, call_id, *succeeded, output)?;
            }
            Ok(())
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
        "INSERT INTO approvals SELECT ?1, run_id, kind, status, created_at, target FROM approvals
         WHERE kind = 'permission' AND status = 'allowed' AND operation_id = (
             SELECT id FROM tool_operations WHERE invocation_id = ?2 AND call_id = ?3
                 AND tool NOT IN ('edit_file', 'create_file')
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
         AND o.arguments_json = ?3 AND o.superseded = 0 AND o.folded = 0
         AND instr(coalesce(o.outcome_json, ''), ?5) != 2
         AND (?6 OR o.rowid > coalesce((SELECT max(e.written) FROM edits e
             WHERE e.run_id = ?4 AND e.state = 'written'), 0))
         AND NOT EXISTS (SELECT 1 FROM session_messages m
             WHERE m.invocation_id = o.invocation_id AND (m.superseded = 1
                 OR m.seq <= coalesce((SELECT resumed FROM objectives WHERE run_id = ?4), 0)))",
        params![
            execution.task.to_string(),
            call.name,
            call.arguments.to_string(),
            execution.run.to_string(),
            format!("error: {EXCESS_CALLS}"),
            Tool::named(&call.name).is_some_and(Tool::edits)
        ],
        |row| row.get(0),
    )?)
}

pub(super) fn settle_tool(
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
        "SELECT coalesce(json_extract(c.config_json, '$.model.settings'), m.model_json),
             m.version, w.root, a.name, c.purpose, c.version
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
    let input = super::origin::handoff(tx, run, &input)?;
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
    let run: String = tx.query_row(
        "SELECT t.run_id FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
         JOIN tasks t ON t.id = a.task_id WHERE i.id = ?1",
        [invocation.to_string()],
        |row| row.get(0),
    )?;
    super::replies::forget(tx, &run)?;
    super::budget::charge(tx, &invocation.to_string())
}

pub(super) fn accept_response(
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
