//! Permissions, the questions only the user answers, and notices of changed inputs.
//!
//! A run records the revision of each permission it used. Changing one names exactly the runs
//! that depend on it, so only those are woken. A notice only saves time: the same comparison is
//! made again before every model call, before every tool and at commit.

use super::{
    Database, Execution, StorageError, Tx, edits,
    execution::{owned, run_status},
    finish::{answer_call, finish, unblock},
    freshness::{self, Boundary, Redo, Verdict},
    notice, parked, parse_id,
};
use crate::tool::{Effect, Tool};
use protocol::{
    AgentId, AgentName, ApprovalKind, Decision, ErrorKind, EventKind, MemoryStatus, OperationId,
    Permission, PermissionView, RunId, WorkspaceId, state::RunState,
};
use rusqlite::{OptionalExtension, params};

/// Whether a tool may run now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authorization {
    Allowed,
    Denied,
    /// The user has been asked.
    Asked,
    Parked,
    Declined,
    /// Something the run already relied on was withdrawn; it has ended.
    Revoked,
    Outdated(&'static str),
}

pub(super) fn grant_key(agent: &str, tool: &str) -> String {
    format!("grant:{agent}:{tool}")
}

pub(super) fn permission_of(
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

/// Ends the run, and says so, if a permission it used or a note it holds is gone.
pub(super) fn enforce_in(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    if super::is_terminal(run_status(tx, run)?) {
        return Ok(true);
    }
    if let Some(reason) = super::delegate::crossing(tx, run)? {
        finish(tx, run, RunState::Failed, None, Some(&reason))?;
        return Ok(true);
    }
    let changed = notice::changed(tx, run)?;
    if changed.is_empty() {
        return Ok(false);
    }
    let agent = agent_of(tx, run)?;
    for (changed_key, revision) in changed {
        if let Some(memory) = changed_key.strip_prefix("mem:") {
            if super::memory::load(tx, memory)?
                .is_some_and(|(note, _)| note.status == MemoryStatus::Forgotten)
            {
                let reason = "something this task was given was forgotten while it ran, \
                              so its result was not accepted";
                finish(tx, run, RunState::Failed, None, Some(reason))?;
                return Ok(true);
            }
            continue;
        }
        // What a search covered stays recorded as it was read; it does not end the run.
        let searched = ["scope:", "topic:", "unclassified:", "rules:", "graph:"];
        if searched.iter().any(|kind| changed_key.starts_with(kind)) {
            continue;
        }
        // Anything unknown is refused, not guessed.
        let Some((_, tool)) = changed_key
            .strip_prefix("grant:")
            .and_then(|rest| rest.split_once(':'))
        else {
            return Err(StorageError::Value(changed_key));
        };
        let now = match tool.strip_prefix(super::folders::PREFIX) {
            Some(folder) => super::folders::rule(tx, &agent, folder)?
                .map_or(Permission::Allow, |(_, permission)| permission),
            None => permission_of(tx, &agent, tool)?,
        };
        if now == Permission::Deny {
            let used = if tool == Tool::EditFiles.name() {
                "change files"
            } else {
                &format!("use {tool}")
            };
            let reason = format!(
                "permission to {used} was withdrawn while this task ran, \
                 so its result was not accepted"
            );
            finish(tx, run, RunState::Failed, None, Some(&reason))?;
            return Ok(true);
        }
        notice::accept(tx, run, &changed_key, revision)?;
    }
    Ok(false)
}

pub(super) fn authorize_in(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
    tool: &str,
) -> Result<Authorization, StorageError> {
    // Before any tool: whatever the run relied on earlier must still hold.
    if enforce_in(tx, execution.run)? {
        return Ok(Authorization::Revoked);
    }
    let acts = Tool::named(tool)
        .is_some_and(|tool| matches!(tool.effect(), Effect::Internal | Effect::External));
    if acts {
        let external = Tool::named(tool)
            .is_some_and(|tool| tool.effect() == Effect::External && !tool.edits());
        let redo = match freshness::assess(tx, execution.run)? {
            Verdict::Fresh => None,
            Verdict::Noted(_) if !external => None,
            Verdict::Noted(_) | Verdict::Added(_) => Some(Redo {
                reason: "a new note, rule or decision arrived",
                boundary: Boundary::Start,
                changed: Vec::new(),
            }),
            Verdict::Redo(redo) => Some(redo),
        };
        if let Some(redo) = redo {
            freshness::rewind(tx, execution.run, &redo, None)?;
            return Ok(Authorization::Outdated(redo.reason));
        }
    }
    let agent = agent_of(tx, execution.run)?;
    if Tool::named(tool).is_some_and(Tool::edits) {
        return edits::authorize(tx, execution, operation, &agent);
    }
    let permission = permission_of(tx, &agent, tool)?;
    let closed = tool == Tool::RunCommand.name()
        && (edits::closed(tx, execution.run)?.is_some()
            || edits::barred(tx, execution.run, Tool::RunCommand)?);
    if permission == Permission::Deny || closed {
        return Ok(Authorization::Denied);
    }
    let mut ask = permission == Permission::Ask;
    let packages = tool == Tool::RunCommand.name() && downloads(tx, operation)?;
    if packages {
        if edits::barred(tx, execution.run, Tool::InstallPackages)? {
            return Ok(Authorization::Denied);
        }
        match permission_of(tx, &agent, Tool::InstallPackages.name())? {
            Permission::Deny => return Ok(Authorization::Denied),
            Permission::Ask => ask = true,
            Permission::Allow => {}
        }
    }
    let place = super::folders::wanted(tx, &operation.to_string())?;
    let mut target = place.as_ref().map(|place| place.target.clone());
    if tool == Tool::WebFetch.name()
        && let Some((address, refused)) =
            super::web::unknown(tx, execution.run, &operation.to_string())?
    {
        if refused {
            return Ok(Authorization::Denied);
        }
        ask = true;
        target = Some(address);
    }
    if (packages || tool == Tool::WebSearch.name()) && exposed(tx, execution.run)? {
        ask = true;
    }
    if (packages || tool == Tool::WebSearch.name()) && crate::guard::keyed(&sending(tx, operation)?)
    {
        ask = false;
    }
    if let Some(place) = &place {
        match super::folders::rule(tx, &agent, &place.folder)? {
            Some((_, Permission::Deny)) => return Ok(Authorization::Denied),
            Some((key, _)) => notice::depend(tx, execution.run, &grant_key(&agent, &key))?,
            None if super::folders::named(tx, execution.run, place)?
                || super::folders::allowed_in_task(tx, execution.run, tool, place)? =>
            {
                tx.execute(
                    "INSERT OR IGNORE INTO approvals
                     VALUES (?1, ?2, 'permission', 'allowed', ?3, ?4)",
                    params![
                        operation.to_string(),
                        execution.run.to_string(),
                        tx.now().0,
                        place.target
                    ],
                )?;
                let key = super::folders::key(&place.folder);
                notice::depend(tx, execution.run, &grant_key(&agent, &key))?;
            }
            None => ask = true,
        }
    }
    if packages && ask {
        match parked::claim(tx, execution.run, operation)? {
            parked::Download::Refused => return Ok(Authorization::Declined),
            parked::Download::Park => {
                tx.execute(
                    "INSERT INTO approvals VALUES (?1, ?2, 'permission', 'pending', ?3, ?4)",
                    params![
                        operation.to_string(),
                        execution.run.to_string(),
                        tx.now().0,
                        target
                    ],
                )?;
                notice::depend(tx, execution.run, &grant_key(&agent, tool))?;
                return Ok(Authorization::Parked);
            }
            parked::Download::Proceed => {}
        }
    }
    if ask {
        tx.execute(
            "INSERT INTO approvals VALUES (?1, ?2, 'permission', 'pending', ?3, ?4)
             ON CONFLICT (operation_id) DO UPDATE SET status = 'pending', target = excluded.target
             WHERE target IS NOT excluded.target",
            params![
                operation.to_string(),
                execution.run.to_string(),
                tx.now().0,
                target
            ],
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
    notice::depend(tx, execution.run, &grant_key(&agent, tool))?;
    Ok(Authorization::Allowed)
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
            authorize_in(tx, execution, operation, tool)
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
        let searches = self.web_search_service()?.is_some();
        let linked = searches || self.linked(execution.session)?;
        for tool in Tool::ALL.into_iter().chain(Tool::WEB) {
            let usable = match tool {
                Tool::WebSearch => searches,
                Tool::WebFetch => linked,
                Tool::Delegate => !delegates.is_empty(),
                // A permission only; there is nothing for a model to call.
                Tool::SharedMemory => false,
                _ => true,
            };
            if usable && permission_of(&self.connection, &agent, tool.name())? != Permission::Deny {
                tools.push(tool);
            }
        }
        if edits::closed(&self.connection, execution.run)?.is_none() {
            if permission_of(&self.connection, &agent, Tool::RunCommand.name())? != Permission::Deny
                && !edits::barred(&self.connection, execution.run, Tool::RunCommand)?
            {
                tools.extend(Tool::RUN);
            }
            if permission_of(&self.connection, &agent, Tool::EditFiles.name())? != Permission::Deny
            {
                tools.extend(Tool::EDIT);
                tools.extend(Tool::NOTE);
            }
        }
        if self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1)",
            [execution.run.to_string()],
            |row| row.get::<_, bool>(0),
        )? {
            tools.push(Tool::Progress);
            if !delegates.is_empty() {
                tools.push(Tool::StopHelper);
            }
        }
        Ok((tools, delegates))
    }

    pub fn is_busy(&self, run: RunId) -> Result<bool, StorageError> {
        Ok(self
            .connection
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1
                     AND status IN ('queued', 'running'))",
            )?
            .query_row([run.to_string()], |row| row.get(0))?)
    }

    /// Whether the run, or anything it delegated, has a question for the user.
    pub fn needs_user(&self, run: RunId) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "WITH RECURSIVE tree (run) AS (
                 SELECT ?1 UNION ALL
                 SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.run)
             SELECT EXISTS (SELECT 1 FROM approvals a JOIN tree t ON t.run = a.run_id
                            WHERE a.status = 'pending')
                 OR EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1 AND stop IS NOT NULL)",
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
        let searches = self.web_search_service()?.is_some();
        let mut views = Tool::ALL
            .into_iter()
            .chain(Tool::WEB)
            .filter(|tool| searches || *tool != Tool::WebSearch)
            .chain(Tool::RUN)
            .chain([Tool::InstallPackages, Tool::EditFiles])
            .map(|tool| {
                Ok(PermissionView {
                    tool: tool.name().to_owned(),
                    permission: permission_of(&self.connection, &agent, tool.name())?,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        views.extend(super::folders::listed(&self.connection, &agent)?);
        Ok(views)
    }

    /// Changes what an agent may do and returns the unfinished runs that relied on the old rule.
    pub fn set_permission(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        tool: &str,
        permission: Permission,
    ) -> Result<Vec<RunId>, StorageError> {
        if tool.starts_with(super::folders::PREFIX) {
            let agent = self.agent(workspace, agent)?.id;
            return self.write(|tx| match permission {
                Permission::Ask => forget(tx, agent, tool),
                _ => grant(tx, agent, tool, permission),
            });
        }
        let Some(tool) = Tool::named(tool) else {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                format!("no tool named `{tool}`"),
            ));
        };
        if tool.edits() {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "use `edit_files` to change what the agent may do with files",
            ));
        }
        if tool == Tool::SharedMemory && permission == Permission::Ask {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "shared notes can only be allowed or denied",
            ));
        }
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
            let found: Option<(String, String, String, String, String, String, bool)> = tx
                .query_row(
                    "SELECT a.run_id, a.kind, r.session_id, o.call_id, o.tool, s.agent_id,
                         coalesce(instr(o.outcome_json, ?2) = 2, 0)
                     FROM approvals a JOIN runs r ON r.id = a.run_id
                     JOIN sessions s ON s.id = r.session_id
                     JOIN tool_operations o ON o.id = a.operation_id
                     WHERE a.operation_id = ?1 AND a.status = 'pending'",
                    params![operation.to_string(), parked::NOT_RUN],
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
            let Some((run, kind, session, call, tool, agent, waiting)) = found else {
                return Err(StorageError::rejected(
                    ErrorKind::NotFound,
                    "that question was already answered or no longer applies",
                ));
            };
            let run: RunId = parse_id(run)?;
            let kind = ApprovalKind::parse(&kind).ok_or(StorageError::Value(kind))?;
            let edits = Tool::named(&tool).is_some_and(Tool::edits);
            if edits && kind == ApprovalKind::Outcome {
                edits::explained_by_user(tx, operation, decision == Decision::Happened)?;
            }
            if decision == Decision::AllowAlways && sends(tx, operation, &tool)? {
                return Err(StorageError::rejected(
                    ErrorKind::InvalidInput,
                    "Ren asks again once a chat has searched or downloaded, so this cannot be \
                     allowed for good",
                ));
            }
            if waiting {
                parked::answer(tx, operation, parse_id(session)?, run, decision)?;
                return Ok(run);
            }
            let site = if tool == Tool::WebFetch.name() {
                let address: Option<String> = tx.query_row(
                    "SELECT target FROM approvals WHERE operation_id = ?1",
                    [operation.to_string()],
                    |row| row.get(0),
                )?;
                address.as_deref().and_then(crate::web::site)
            } else {
                None
            };
            // The answer handed to the model, or none if the tool should now run.
            let (status, told) = match (kind, decision) {
                (ApprovalKind::Permission, Decision::AllowOnce) => ("allowed", None),
                (ApprovalKind::Permission, Decision::AllowTask) if edits => ("allowed", None),
                (ApprovalKind::Permission, Decision::AllowTask | Decision::AllowAlways)
                    if site.is_some() =>
                {
                    let site = site.unwrap_or_default();
                    tx.execute(
                        "UPDATE approvals SET target = ?2 WHERE operation_id = ?1",
                        params![operation.to_string(), format!("{}{site}", super::web::SITE)],
                    )?;
                    ("allowed", None)
                }
                (ApprovalKind::Permission, Decision::AllowAlways) if !edits => {
                    let place = super::folders::wanted(tx, &operation.to_string())?;
                    let target: Option<String> = tx.query_row(
                        "SELECT target FROM approvals WHERE operation_id = ?1",
                        [operation.to_string()],
                        |row| row.get(0),
                    )?;
                    let same = place.as_ref().map(|place| &place.target) == target.as_ref();
                    if same {
                        let asked = match downloads(tx, operation)? {
                            true => Tool::InstallPackages.name().to_owned(),
                            false => tool.clone(),
                        };
                        let granted = place.map_or(asked, |p| super::folders::key(&p.folder));
                        grant(tx, parse_id(agent)?, &granted, Permission::Allow)?;
                    }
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

fn release(tx: &Tx<'_>, agent: AgentId, tool: &str) -> Result<(), StorageError> {
    let searching = tool == Tool::WebSearch.name();
    let mut statement = tx.prepare_cached(
        "SELECT a.operation_id, a.run_id FROM approvals a
         JOIN tool_operations o ON o.id = a.operation_id
         JOIN runs r ON r.id = a.run_id JOIN sessions s ON s.id = r.session_id
         WHERE a.status = 'pending' AND a.kind = 'permission' AND s.agent_id = ?1 AND o.tool = ?2
             AND a.target IS NULL AND json_extract(o.arguments_json, '$.packages') IS NOT 1",
    )?;
    let waiting = statement
        .query_map(params![agent.to_string(), tool], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (operation, run) in waiting {
        let run = parse_id(run)?;
        if searching && exposed(tx, run)? {
            continue;
        }
        tx.execute(
            "UPDATE approvals SET status = 'allowed' WHERE operation_id = ?1",
            [operation],
        )?;
        unblock(tx, run)?;
    }
    Ok(())
}

fn exposed(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(super::origin::read_by(tx, run)?.untrusted())
}

fn sends(tx: &Tx<'_>, operation: OperationId, tool: &str) -> Result<bool, StorageError> {
    Ok(tool == Tool::WebSearch.name()
        || tool == Tool::RunCommand.name() && downloads(tx, operation)?)
}

/// Stores a rule, advances its revision and names the unfinished runs that used it.
fn forget(tx: &Tx<'_>, agent: AgentId, tool: &str) -> Result<Vec<RunId>, StorageError> {
    tx.execute(
        "DELETE FROM grants WHERE agent_id = ?1 AND tool = ?2",
        params![agent.to_string(), tool],
    )?;
    tx.event(EventKind::PermissionChanged { agent })?;
    notice::advance(tx, &grant_key(&agent.to_string(), tool))
}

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
    tx.event(EventKind::PermissionChanged { agent })?;
    if permission == Permission::Allow {
        release(tx, agent, tool)?;
    }
    notice::advance(tx, &grant_key(&agent.to_string(), tool))
}

fn sending(tx: &Tx<'_>, operation: OperationId) -> Result<String, StorageError> {
    Ok(tx.query_row(
        "SELECT coalesce(json_extract(arguments_json, '$.command'),
                         json_extract(arguments_json, '$.query'), '')
         FROM tool_operations WHERE id = ?1",
        [operation.to_string()],
        |row| row.get(0),
    )?)
}

fn downloads(tx: &Tx<'_>, operation: OperationId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT json_extract(arguments_json, '$.packages') IS 1 FROM tool_operations
         WHERE id = ?1",
        [operation.to_string()],
        |row| row.get(0),
    )?)
}
