//! Permissions, the questions only the user answers, and notices of changed inputs.
//!
//! A run records the revision of each permission it used. Changing one names exactly the runs
//! that depend on it, so only those are woken. A notice only saves time: the same comparison is
//! made again before every model call, before every tool and at commit.

use super::{
    Database, Execution, StorageError, Tx,
    execution::{owned, run_status},
    finish::{answer_call, finish, unblock},
    parse_id,
};
use crate::tool::Tool;
use protocol::{
    AgentId, AgentName, ApprovalKind, Decision, ErrorKind, EventKind, OperationId, Permission,
    PermissionView, RunId, WorkspaceId, state::RunState,
};
use rusqlite::{OptionalExtension, params};

/// Whether a tool may run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authorization {
    Allowed,
    Denied,
    /// The user has been asked.
    Asked,
}

fn key(agent: &str, tool: &str) -> String {
    format!("grant:{agent}:{tool}")
}

fn permission_of(
    connection: &rusqlite::Connection,
    agent: &str,
    tool: &str,
) -> Result<Permission, StorageError> {
    let stored: Option<String> = connection
        .query_row(
            "SELECT permission FROM grants WHERE agent_id = ?1 AND tool = ?2",
            [agent, tool],
            |row| row.get(0),
        )
        .optional()?;
    match stored {
        Some(text) => Permission::parse(&text).ok_or(StorageError::Value(text)),
        None => Ok(Tool::named(tool).map_or(Permission::Deny, Tool::default_permission)),
    }
}

fn agent_of(tx: &Tx<'_>, run: RunId) -> Result<String, StorageError> {
    Ok(tx.query_row(
        "SELECT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

/// Compares what the run relied on with what is current. A permission that was taken away ends
/// the run, whether or not its model ever hears of it. Returns whether it ended.
pub(super) fn enforce_in(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    if super::is_terminal(run_status(tx, run)?) {
        return Ok(true);
    }
    let mut statement = tx.prepare_cached(
        "SELECT d.key, v.revision FROM run_dependencies d JOIN revisions v ON v.key = d.key
         WHERE d.run_id = ?1 AND v.revision != d.revision",
    )?;
    let changed = statement
        .query_map([run.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if changed.is_empty() {
        return Ok(false);
    }
    let agent = agent_of(tx, run)?;
    for (changed_key, revision) in changed {
        let tool = changed_key.rsplit(':').next().unwrap_or_default();
        if permission_of(tx, &agent, tool)? == Permission::Deny {
            let reason = format!(
                "permission to use {tool} was withdrawn while this task ran, \
                 so its result was not accepted"
            );
            finish(tx, run, RunState::Failed, None, Some(&reason))?;
            return Ok(true);
        }
        tx.execute(
            "UPDATE run_dependencies SET revision = ?3 WHERE run_id = ?1 AND key = ?2",
            params![run.to_string(), changed_key, revision],
        )?;
    }
    Ok(false)
}

impl Database {
    pub fn enforce(&mut self, run: RunId) -> Result<bool, StorageError> {
        self.write(|tx| enforce_in(tx, run))
    }

    /// Checks the permission at the moment of use, asking the user if that is the rule, and
    /// records that the run now depends on it.
    pub fn authorize(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        tool: &str,
    ) -> Result<Authorization, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let agent = agent_of(tx, execution.run)?;
            let permission = permission_of(tx, &agent, tool)?;
            if permission == Permission::Deny {
                return Ok(Authorization::Denied);
            }
            if permission == Permission::Ask {
                tx.execute(
                    "INSERT OR IGNORE INTO approvals VALUES (?1, ?2, 'permission', 'pending', ?3)",
                    params![operation.to_string(), execution.run.to_string(), tx.now().0],
                )?;
                let status: String = tx.query_row(
                    "SELECT status FROM approvals WHERE operation_id = ?1",
                    [operation.to_string()],
                    |row| row.get(0),
                )?;
                if status != "allowed" {
                    return Ok(Authorization::Asked);
                }
            }
            let key = key(&agent, tool);
            tx.execute(
                "INSERT OR IGNORE INTO run_dependencies VALUES
                 (?1, ?2, coalesce((SELECT revision FROM revisions WHERE key = ?2), 0))",
                params![execution.run.to_string(), key],
            )?;
            // A key without a revision row could not be compared later.
            tx.execute("INSERT OR IGNORE INTO revisions VALUES (?1, 0)", [key])?;
            Ok(Authorization::Allowed)
        })
    }

    /// The tools to offer this run, and the agents it could delegate to.
    pub fn offered(
        &self,
        execution: &Execution,
    ) -> Result<(Vec<Tool>, Vec<AgentName>), StorageError> {
        let agent: String = self.connection.query_row(
            "SELECT agent_id FROM sessions WHERE id = ?1",
            [execution.session.to_string()],
            |row| row.get(0),
        )?;
        let delegates = self.delegates(execution)?;
        let mut tools = Vec::new();
        for tool in Tool::ALL {
            let usable = tool != Tool::Delegate || !delegates.is_empty();
            if usable && permission_of(&self.connection, &agent, tool.name())? != Permission::Deny {
                tools.push(tool);
            }
        }
        Ok((tools, delegates))
    }

    /// Whether the run, or anything it delegated, has a question for the user.
    pub fn needs_user(&self, run: RunId) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "WITH RECURSIVE tree (run) AS (
                 SELECT ?1 UNION ALL
                 SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.run)
             SELECT EXISTS (SELECT 1 FROM approvals a JOIN tree t ON t.run = a.run_id
                            WHERE a.status = 'pending')",
            [run.to_string()],
            |row| row.get(0),
        )?)
    }

    pub fn permissions(
        &self,
        workspace: WorkspaceId,
        agent: &AgentName,
    ) -> Result<Vec<PermissionView>, StorageError> {
        let agent = self.agent(workspace, agent)?.id.to_string();
        Tool::ALL
            .into_iter()
            .map(|tool| {
                Ok(PermissionView {
                    tool: tool.name().to_owned(),
                    permission: permission_of(&self.connection, &agent, tool.name())?,
                })
            })
            .collect()
    }

    /// Changes what an agent may do and returns the unfinished runs that relied on the old rule.
    pub fn set_permission(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        tool: &str,
        permission: Permission,
    ) -> Result<Vec<RunId>, StorageError> {
        let Some(tool) = Tool::named(tool) else {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                format!("no tool named `{tool}`"),
            ));
        };
        let agent = self.agent(workspace, agent)?.id;
        self.write(|tx| grant(tx, agent, tool.name(), permission))
    }

    /// Applies the user's answer. Only the first answer to a question counts.
    pub fn decide(
        &mut self,
        operation: OperationId,
        decision: Decision,
    ) -> Result<RunId, StorageError> {
        self.write(|tx| {
            let found: Option<(String, String, String, String, String, String)> = tx
                .query_row(
                    "SELECT a.run_id, a.kind, r.session_id, o.call_id, o.tool, s.agent_id
                     FROM approvals a JOIN runs r ON r.id = a.run_id
                     JOIN sessions s ON s.id = r.session_id
                     JOIN tool_operations o ON o.id = a.operation_id
                     WHERE a.operation_id = ?1 AND a.status = 'pending'",
                    [operation.to_string()],
                    |row| {
                        Ok((
                            row.get(0)?,
                            row.get(1)?,
                            row.get(2)?,
                            row.get(3)?,
                            row.get(4)?,
                            row.get(5)?,
                        ))
                    },
                )
                .optional()?;
            let Some((run, kind, session, call, tool, agent)) = found else {
                return Err(StorageError::rejected(
                    ErrorKind::NotFound,
                    "that question was already answered or no longer applies",
                ));
            };
            let run: RunId = parse_id(run)?;
            let kind = ApprovalKind::parse(&kind).ok_or(StorageError::Value(kind))?;
            // The answer handed to the model, or none if the tool should now run.
            let (status, told) = match (kind, decision) {
                (ApprovalKind::Permission, Decision::AllowOnce) => ("allowed", None),
                (ApprovalKind::Permission, Decision::AllowAlways) => {
                    grant(tx, parse_id(agent)?, &tool, Permission::Allow)?;
                    ("allowed", None)
                }
                (ApprovalKind::Permission, Decision::Deny) => (
                    "denied",
                    Some((false, "error: the user denied this action")),
                ),
                (ApprovalKind::Outcome, Decision::Happened) => (
                    "resolved",
                    Some((true, "the user confirmed this action did happen")),
                ),
                (ApprovalKind::Outcome, Decision::DidNotHappen) => (
                    "resolved",
                    Some((
                        false,
                        "error: the user confirmed this action did not happen",
                    )),
                ),
                _ => {
                    return Err(StorageError::rejected(
                        ErrorKind::InvalidInput,
                        "that answer does not fit this question",
                    ));
                }
            };
            tx.execute(
                "UPDATE approvals SET status = ?2 WHERE operation_id = ?1",
                params![operation.to_string(), status],
            )?;
            if let Some((succeeded, output)) = told {
                answer_call(
                    tx,
                    run,
                    &session,
                    &operation.to_string(),
                    &call,
                    succeeded,
                    output,
                )?;
            }
            unblock(tx, run)?;
            Ok(run)
        })
    }
}

/// Stores a rule, advances its revision and names the unfinished runs that used it.
fn grant(
    tx: &Tx<'_>,
    agent: AgentId,
    tool: &str,
    permission: Permission,
) -> Result<Vec<RunId>, StorageError> {
    tx.execute(
        "INSERT INTO grants VALUES (?1, ?2, ?3)
         ON CONFLICT (agent_id, tool) DO UPDATE SET permission = excluded.permission",
        params![agent.to_string(), tool, permission.as_str()],
    )?;
    let key = key(&agent.to_string(), tool);
    tx.execute(
        "INSERT INTO revisions VALUES (?1, 1)
         ON CONFLICT (key) DO UPDATE SET revision = revision + 1",
        [&key],
    )?;
    tx.event(EventKind::PermissionChanged { agent })?;
    let mut statement = tx.prepare_cached(
        "SELECT r.id FROM run_dependencies d JOIN runs r ON r.id = d.run_id
         WHERE d.key = ?1 AND r.status IN ('queued', 'running', 'waiting')",
    )?;
    let runs = statement
        .query_map([key], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    runs.into_iter().map(parse_id).collect()
}
