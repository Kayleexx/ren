//! A task handing part of its work to another agent. The child is an ordinary run, so claiming,
//! recovery and cancellation need nothing special.

use super::{
    Database, Execution, MAX_PENDING_RUNS, RunConfig, StorageError, Tx,
    execution::{owned, pin_config, run_status, set_task},
    finish::unfinished_children,
    parse_id,
    policy::permission_of,
};
use crate::{
    model::ToolCall,
    tool::{self, Delegation, Tool},
};
use protocol::{
    AgentId, AgentName, ErrorKind, EventKind, MessageId, ModelSettings, OperationId, Permission,
    RequestId, RunId, SessionId, TaskId, TaskText, WorkspaceId,
    state::{AgentState, AttemptState, RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};

/// A user's task may delegate, and what it delegates may delegate once more.
pub const MAX_DEPTH: u32 = 2;
pub const MAX_CHILDREN: u32 = 4;

fn nobody(wanted: &str, allowed: &[AgentName]) -> String {
    let names: Vec<&str> = allowed.iter().take(8).map(AgentName::as_str).collect();
    let instead = if names.is_empty() {
        "nobody can be asked here".to_owned()
    } else {
        format!("you can ask: {}", names.join(", "))
    };
    let wanted: String = wanted.chars().take(64).collect();
    format!(
        "there is no agent you can ask named `{wanted}`; {instead}. Do the work with your own \
         tools if none fits"
    )
}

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

    pub fn unaskable(
        &self,
        execution: &Execution,
        call: &ToolCall,
    ) -> Result<Option<String>, StorageError> {
        let wanted = match tool::delegation(call) {
            Ok(wanted) => wanted,
            Err(error) => return Ok(Some(error)),
        };
        let allowed = self.delegates(execution)?;
        let known = |name: &AgentName| name.as_str().eq_ignore_ascii_case(&wanted.agent);
        Ok((!allowed.iter().any(known)).then(|| nobody(&wanted.agent, &allowed)))
    }

    /// Queues the child once, however often the same operation is retried. The inner error is a
    /// refusal the model is told about.
    pub fn delegate(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        request: &Delegation,
    ) -> Result<Result<(), String>, StorageError> {
        let (agent, task) = (request.agent.as_str(), request.task.as_str());
        let allowed = self.delegates(execution)?;
        let Some(agent) = allowed
            .iter()
            .find(|name| name.as_str().eq_ignore_ascii_case(agent))
            .cloned()
        else {
            return Ok(Err(nobody(agent, &allowed)));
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
            if let Some(refusal) =
                super::objective::taken(tx, execution.run, &request.requirements)?
            {
                return Ok(Err(refusal));
            }
            let parent = Parent {
                run: execution.run,
                session: execution.session,
                config: &execution.config,
            };
            create_child(tx, &parent, operation, &agent, &task)
        })
    }

    pub fn ask_helper(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        helper: &AgentName,
        task: &TaskText,
        request: RequestId,
    ) -> Result<(RunId, AgentId), StorageError> {
        let refuse = |reason: String| StorageError::rejected(ErrorKind::InvalidInput, reason);
        let owner = self.agent(workspace, agent)?;
        let helper = self.agent(workspace, helper)?;
        if owner.id == helper.id {
            return Err(refuse(format!("@{agent} cannot ask itself for help")));
        }
        if [owner.status, helper.status].contains(&AgentState::Disabled) {
            return Err(refuse("agent is disabled".to_owned()));
        }
        if permission_of(
            &self.connection,
            &owner.id.to_string(),
            Tool::Delegate.name(),
        )? == Permission::Deny
        {
            return Err(refuse(format!(
                "@{agent} is not allowed to ask other agents; change it under permissions"
            )));
        }
        self.write(|tx| {
            let repeated: Option<String> = tx
                .query_row(
                    "SELECT id FROM runs WHERE request_id = ?1",
                    [request.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(run) = repeated {
                return Ok((parse_id(run)?, helper.id));
            }
            let session = tx.session_of(owner.id)?;
            let run = RunId::new(tx.new_id());
            let input = format!("ask @{}: {}", helper.name, task.as_str());
            tx.execute(
                "INSERT INTO runs (id, session_id, request_id, status, created_at, input, asked)
                 VALUES (?1, ?2, ?3, 'waiting', ?4, ?5, 1)",
                params![
                    run.to_string(),
                    session.to_string(),
                    request.to_string(),
                    tx.now().0,
                    input
                ],
            )?;
            let own_task = TaskId::new(tx.new_id());
            tx.execute(
                "INSERT INTO tasks (id, run_id, status, wait_reason, created_at)
                 VALUES (?1, ?2, 'waiting', 'dependency', ?3)",
                params![own_task.to_string(), run.to_string(), tx.now().0],
            )?;
            let operation = OperationId::new(tx.new_id());
            let arguments = serde_json::json!({
                "agent": helper.name.as_str(),
                "task": task.as_str(),
            });
            tx.execute(
                "INSERT INTO tool_operations
                 (id, task_id, tool, arguments_json, status, created_at, call_id, effect)
                 VALUES (?1, ?2, ?3, ?4, 'intent', ?5, ?1, 'internal')",
                params![
                    operation.to_string(),
                    own_task.to_string(),
                    Tool::Delegate.name(),
                    arguments.to_string(),
                    tx.now().0
                ],
            )?;
            pin_config(tx, run)?;
            let config = config_of(tx, run)?;
            let parent = Parent {
                run,
                session,
                config: &config,
            };
            create_child(tx, &parent, operation, &helper.name, task)?.map_err(refuse)?;
            tx.event(EventKind::RunWaiting { run })?;
            Ok((run, helper.id))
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
            } else if !super::objective::asynchronous(tx, execution.run)?
                && !unfinished_children(tx, execution.run)?.is_empty()
            {
                WaitReason::Dependency
            } else {
                return Ok(false);
            };
            park(tx, execution, reason)?;
            Ok(true)
        })
    }
}

impl Database {
    pub fn step_aside(&mut self, execution: &Execution) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if !waits_behind(tx, execution)? {
                return Ok(false);
            }
            end_attempt(tx, execution)?;
            set_task(tx, execution.task, TaskState::Ready)?;
            tx.execute(
                "UPDATE tasks SET claimed_by = NULL, lease_until = 0 WHERE id = ?1",
                [execution.task.to_string()],
            )?;
            Ok(true)
        })
    }

    pub fn holds_up_the_user(&mut self, execution: &Execution) -> Result<bool, StorageError> {
        self.write(|tx| waits_behind(tx, execution))
    }
}

fn waits_behind(tx: &Tx<'_>, execution: &Execution) -> Result<bool, StorageError> {
    if !super::objective::asynchronous(tx, execution.run)? {
        return Ok(tx
            .prepare_cached(
                "SELECT NOT EXISTS (SELECT 1 FROM runs m
                         LEFT JOIN runs p ON p.id = m.parent_run
                         WHERE m.id = ?2 AND (m.hurried OR coalesce(p.hurried, 0)))
                     AND EXISTS (
                     SELECT 1 FROM sessions s INDEXED BY sessions_by_agent
                     CROSS JOIN runs r INDEXED BY runs_by_session
                         ON r.session_id = s.id AND r.status IN ('queued', 'running')
                     WHERE s.agent_id = (SELECT agent_id FROM sessions WHERE id = ?1)
                       AND r.id != ?2
                       AND (r.status = 'queued' OR EXISTS (SELECT 1 FROM tasks t
                            WHERE t.run_id = r.id AND t.status = 'ready' AND t.lease_until IS NULL))
                       AND (r.hurried OR EXISTS
                            (SELECT 1 FROM runs p WHERE p.id = r.parent_run AND p.hurried)))",
            )?
            .query_row(
                [execution.session.to_string(), execution.run.to_string()],
                |row| row.get(0),
            )?);
    }
    Ok(tx
        .prepare_cached(
            "SELECT EXISTS (SELECT 1 FROM sessions s INDEXED BY sessions_by_agent
             CROSS JOIN runs r INDEXED BY runs_by_session
                 ON r.session_id = s.id AND r.status IN ('queued', 'running')
             WHERE s.agent_id = (SELECT agent_id FROM sessions WHERE id = ?1)
               AND (r.status = 'queued' OR EXISTS (SELECT 1 FROM tasks t WHERE t.run_id = r.id
                    AND t.status = 'ready' AND t.lease_until IS NULL))
               AND (s.delegated = 0
                    OR EXISTS (SELECT 1 FROM runs p WHERE p.id = r.parent_run
                        AND (p.asked = 1 OR p.hurried = 1))
                    OR NOT EXISTS (WITH RECURSIVE above (id) AS (
                            SELECT r.parent_run
                            UNION ALL
                            SELECT p.parent_run FROM runs p JOIN above ON p.id = above.id)
                        SELECT 1 FROM above JOIN objectives g ON g.run_id = above.id))
               AND NOT EXISTS (SELECT 1 FROM objectives o WHERE o.run_id = r.id))",
        )?
        .query_row([execution.session.to_string()], |row| row.get(0))?)
}

fn end_attempt(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let ended = AttemptState::Running.transition(AttemptState::Succeeded)?;
    tx.execute(
        "UPDATE attempts SET status = ?2, ended_at = ?3 WHERE id = ?1",
        params![execution.attempt.to_string(), ended.as_str(), tx.now().0],
    )?;
    Ok(())
}

pub(super) fn park(
    tx: &Tx<'_>,
    execution: &Execution,
    reason: WaitReason,
) -> Result<(), StorageError> {
    // The attempt ran as far as it could; resuming starts a new one.
    end_attempt(tx, execution)?;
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
    Ok(())
}

struct Parent<'a> {
    run: RunId,
    session: SessionId,
    config: &'a RunConfig,
}

pub(super) fn crossing(tx: &Tx<'_>, run: RunId) -> Result<Option<String>, StorageError> {
    let found: Option<(String, String, String)> = tx
        .prepare_cached(
            "SELECT c.config_json, p.config_json, s.agent_id FROM runs c
             JOIN runs p ON p.id = c.parent_run JOIN sessions s ON s.id = c.session_id
             WHERE c.id = ?1 AND c.config_json IS NOT NULL AND p.config_json IS NOT NULL",
        )?
        .query_row([run.to_string()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    let Some((child, parent, agent)) = found else {
        return Ok(None);
    };
    let child: RunConfig = serde_json::from_str(&child)?;
    let parent: RunConfig = serde_json::from_str(&parent)?;
    if child.model.place() == parent.model.place()
        || super::agents::own_model(tx, &agent)?.is_some_and(|own| own.takes_outside_work)
    {
        return Ok(None);
    }
    Ok(Some(format!(
        "permission to pass work between {} and {} was withdrawn; nothing more is sent, and what \
         was already sent cannot be taken back",
        parent.model.describe(),
        child.model.describe()
    )))
}

fn config_of(tx: &Tx<'_>, run: RunId) -> Result<RunConfig, StorageError> {
    let pinned: String = tx.query_row(
        "SELECT config_json FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&pinned)?)
}

fn workspace_model(tx: &Tx<'_>, agent: &str, version: u32) -> Result<ModelSettings, StorageError> {
    let json: String = tx.query_row(
        "SELECT m.model_json FROM agents a JOIN workspace_models m
             ON m.workspace_id = a.workspace_id AND m.version = ?2
         WHERE a.id = ?1",
        params![agent, version],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&json)?)
}

fn create_child(
    tx: &Tx<'_>,
    parent: &Parent<'_>,
    operation: OperationId,
    agent: &AgentName,
    task: &TaskText,
) -> Result<Result<(), String>, StorageError> {
    let children: u32 = tx.query_row(
        "SELECT count(*) FROM runs c WHERE c.parent_run = ?1 AND NOT EXISTS (
             SELECT 1 FROM tool_operations o LEFT JOIN session_messages m
                 ON m.invocation_id = o.invocation_id AND m.superseded = 1
             WHERE o.id = c.parent_operation AND (o.superseded = 1 OR m.seq IS NOT NULL))",
        [parent.run.to_string()],
        |row| row.get(0),
    )?;
    let coordinating = super::objective::asynchronous(tx, parent.run)?;
    let neutral = if coordinating {
        super::objective::neutral(tx, parent.run, task.as_str())?
    } else {
        None
    };
    let task = neutral.as_deref().unwrap_or(task.as_str());
    if coordinating {
        if let Some(call) = super::objective::same_work(tx, parent.run, agent, task)? {
            return Ok(Err(format!(
                "@{agent} is already working on exactly this (assigned in {call}); its report \
                 arrives as a message"
            )));
        }
        let root = super::budget::root_of(tx, parent.run)?;
        let (active, allowed) = super::objective::active_helpers(tx, root)?;
        if active >= allowed {
            return Ok(Err(format!(
                "{active} helpers are already working, the most this objective allows at once; \
                 wait for a report or stop one"
            )));
        }
    } else if children >= MAX_CHILDREN {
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
        params![parent.session.to_string(), agent.as_str()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let own = super::agents::own_model(tx, &target)?;
    let (home, open) = match &own {
        Some(own) => (own.settings.clone(), own.takes_outside_work),
        None => (
            workspace_model(tx, &target, parent.config.model_version)?,
            false,
        ),
    };
    if !open && home.place() != parent.config.model.place() {
        return Ok(Err(format!(
            "@{agent} works with {}, and the user has not allowed work to pass between that and \
             this task's model; do it yourself or ask another agent",
            home.describe()
        )));
    }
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
            task,
            parent.run.to_string(),
            operation.to_string()
        ],
    )?;
    super::seen::copy(tx, parent.run, run)?;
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
    let mut config = config_of(tx, run)?;
    if own.is_none() {
        config.model = parent.config.model.clone();
        config.model_version = parent.config.model_version;
    }
    config.root = parent.config.root.clone();
    tx.execute(
        "UPDATE runs SET config_json = ?2 WHERE id = ?1",
        params![run.to_string(), serde_json::to_string(&config)?],
    )?;
    tx.event(EventKind::RunQueued { run })?;
    if coordinating {
        let call: String = tx.query_row(
            "SELECT call_id FROM tool_operations WHERE id = ?1",
            [operation.to_string()],
            |row| row.get(0),
        )?;
        let output = super::objective::assigned(agent, &call);
        let session = parent.session.to_string();
        super::finish::answer_call(
            tx,
            parent.run,
            &session,
            &operation.to_string(),
            &call,
            true,
            &output,
        )?;
    }
    Ok(Ok(()))
}
