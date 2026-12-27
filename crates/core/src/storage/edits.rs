use super::{
    Database, Execution, RunConfig, StorageError, Tx,
    attach::attached,
    execution::{owned, run_status},
    finish::{answer_call, unblock},
    is_terminal, notice, parse_id,
    policy::{Authorization, grant_key, permission_of},
};
use crate::tool::{Change, Sandbox, Staged, Standing, Tool, temporary};
use protocol::{
    AgentName, DiffView, EditView, ErrorKind, InvocationId, OperationId, Permission, RunId,
    SessionId, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::path::PathBuf;

const MANY_FILES: u32 = 20;
pub(super) const ABOVE: &str = "WITH RECURSIVE above (id, parent) AS (
         SELECT id, parent_run FROM runs WHERE id = ?1
         UNION ALL SELECT r.id, r.parent_run FROM runs r JOIN above a ON r.id = a.parent)";
const BELOW: &str = "WITH RECURSIVE below (id) AS (SELECT ?1
         UNION ALL SELECT r.id FROM runs r JOIN below b ON r.parent_run = b.id)";
const ON_DISK: &str =
    "(e.draft_id IS NULL OR e.draft_id IN (SELECT id FROM drafts WHERE state = 'applied'))";
const RECENT: u32 = 2000;

const SHOWN_DIFFS: usize = 96 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OwnEdit {
    pub path: String,
    pub after: String,
    pub created: bool,
    pub(super) written: i64,
}

#[derive(Debug, Default)]
pub struct Known {
    pub reads: Vec<(i64, String, String)>,
    pub edits: Vec<OwnEdit>,
}

impl Known {
    pub fn last(&self, path: &str) -> Option<&OwnEdit> {
        self.edits.iter().rev().find(|edit| edit.path == path)
    }

    pub fn since<'a>(
        &'a self,
        last: Option<&'a OwnEdit>,
    ) -> impl Iterator<Item = (&'a str, &'a str)> {
        self.reads
            .iter()
            .filter(move |(at, ..)| last.is_none_or(|edit| *at > edit.written))
            .map(|(_, arguments, before)| (arguments.as_str(), before.as_str()))
    }
}

#[derive(Debug)]
pub struct Open {
    pub operation: OperationId,
    pub root: PathBuf,
    pub change: Change,
    pub undoing: bool,
}

#[derive(Clone, Debug)]
pub struct Latest {
    pub path: String,
    pub after: String,
    pub agent: AgentName,
}

fn change(row: &Row<'_>) -> Result<Change, rusqlite::Error> {
    Ok(Change {
        path: row.get("path")?,
        from: row.get("moved_from")?,
        at: row.get("at")?,
        old: row.get("old")?,
        new: row.get("new")?,
        before: row.get("before_hash")?,
        after: row.get("after_hash")?,
    })
}

pub(super) fn listed(row: &Row<'_>) -> Result<Option<EditView>, rusqlite::Error> {
    let Some(path) = row.get("path")? else {
        return Ok(None);
    };
    Ok(Some(EditView {
        path,
        added: row.get("added")?,
        removed: row.get("removed")?,
        creates: row.get("creates")?,
        risk: row.get("risk")?,
        undone: row.get::<_, String>("state")? == "undone",
    }))
}

pub(super) fn propose(
    tx: &Tx<'_>,
    run: RunId,
    operation: OperationId,
    staged: &Staged,
) -> Result<(), StorageError> {
    let change = &staged.change;
    tx.execute(
        "INSERT OR IGNORE INTO edits (operation_id, run_id, path, at, old, new, before_hash,
             after_hash, first, diff, added, removed, risk, moved_from)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
        params![
            operation.to_string(),
            run.to_string(),
            change.path,
            change.at,
            change.old,
            change.new,
            change.before,
            change.after,
            staged.first,
            staged.diff,
            staged.added,
            staged.removed,
            staged.risk,
            change.from
        ],
    )?;
    Ok(())
}

pub(super) fn own(connection: &Connection, run: RunId) -> Result<Vec<OwnEdit>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "{BELOW} SELECT path, after_hash, before_hash IS NULL, written, rowid AS at FROM edits
         WHERE run_id IN below AND state = 'written'
         UNION ALL SELECT moved_from, '', 0, written, rowid FROM edits
         WHERE run_id IN below AND state = 'written' AND moved_from IS NOT NULL
         ORDER BY written, at"
    ))?;
    let found = statement
        .query_map([run.to_string()], |row| {
            Ok(OwnEdit {
                path: row.get(0)?,
                after: row.get(1)?,
                created: row.get(2)?,
                written: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

pub(super) fn later(edits: &[OwnEdit], at: i64) -> Vec<OwnEdit> {
    let mut found: Vec<OwnEdit> = Vec::new();
    for edit in edits.iter().filter(|edit| edit.written >= at) {
        match found.iter_mut().find(|earlier| earlier.path == edit.path) {
            Some(earlier) => {
                earlier.after.clone_from(&edit.after);
                earlier.created |= edit.created;
            }
            None => found.push(edit.clone()),
        }
    }
    found
}

pub(super) fn closed(
    connection: &Connection,
    run: RunId,
) -> Result<Option<&'static str>, StorageError> {
    let redo: bool = connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM auto_redos WHERE run_id = ?1)",
        [run.to_string()],
        |row| row.get(0),
    )?;
    if redo {
        return Ok(Some(
            "a check that runs by itself only reads; it never changes files",
        ));
    }
    Ok(barred(connection, run, Tool::EditFiles)?
        .then_some("the agent that asked may not change files"))
}

pub(super) fn barred(
    connection: &Connection,
    run: RunId,
    tool: Tool,
) -> Result<bool, StorageError> {
    let above = connection
        .prepare_cached(&format!(
            "{ABOVE} SELECT s.agent_id FROM above a JOIN runs r ON r.id = a.id
             JOIN sessions s ON s.id = r.session_id WHERE a.id != ?1"
        ))?
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for agent in above {
        if permission_of(connection, &agent, tool.name())? == Permission::Deny {
            return Ok(true);
        }
    }
    Ok(false)
}

const TREE: &str = "tree (id) AS (SELECT id FROM above WHERE parent IS NULL
         UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)";
const FROM_WEB: &str = "o.tool IN ('web_search', 'web_fetch') AND o.status = 'succeeded'";
const SOURCE: &str = "coalesce(json_extract(o.arguments_json, '$.url'),
         'a search for ' || json_extract(o.arguments_json, '$.query'), '')";
const SOURCE_SHOWN: usize = 120;

fn web_source(tx: &Tx<'_>, run: RunId) -> Result<Option<String>, StorageError> {
    let found: Option<String> = tx
        .query_row(
            &format!(
                "{ABOVE}, {TREE}
                 SELECT {SOURCE} FROM tree CROSS JOIN tasks k ON k.run_id = tree.id
                 CROSS JOIN tool_operations o ON o.task_id = k.id
                 WHERE {FROM_WEB} ORDER BY o.rowid DESC LIMIT 1"
            ),
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(source) = found {
        return Ok(Some(named("this task has read web pages", &source)));
    }
    let found: Option<String> = tx
        .query_row(
            &format!(
                "{ABOVE}, {TREE},
                 asked (id, session, at) AS (SELECT r.id, r.session_id, r.rowid FROM runs r
                     WHERE r.id = (SELECT id FROM above WHERE parent IS NULL)),
                 shown (at) AS (SELECT min(r.rowid) FROM tree
                     CROSS JOIN tasks k ON k.run_id = tree.id
                     CROSS JOIN attempts a ON a.task_id = k.id
                     CROSS JOIN model_invocations i ON i.attempt_id = a.id
                     CROSS JOIN context_blocks b ON b.invocation_id = i.id
                     CROSS JOIN runs r ON r.id = b.source
                     WHERE b.kind IN ('conversation', 'summary')
                         AND r.session_id = (SELECT session FROM asked)),
                 earlier (id, at) AS (SELECT r.id, r.rowid FROM runs r, asked, shown
                     WHERE r.session_id = asked.session AND r.rowid >= shown.at
                         AND r.rowid < asked.at
                     UNION ALL SELECT r.id, e.at FROM runs r JOIN earlier e ON r.parent_run = e.id)
                 SELECT {SOURCE} FROM earlier e CROSS JOIN tasks k ON k.run_id = e.id
                 CROSS JOIN tool_operations o ON o.task_id = k.id
                 WHERE {FROM_WEB} ORDER BY e.at DESC, o.rowid DESC LIMIT 1"
            ),
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    Ok(found.map(|source| named("an earlier turn here read web pages", &source)))
}

fn named(what: &str, source: &str) -> String {
    let source: String = source.chars().take(SOURCE_SHOWN).collect();
    if source.is_empty() {
        what.to_owned()
    } else {
        format!("{what}: {source}")
    }
}

pub(super) fn grown_risky(
    tx: &Tx<'_>,
    run: RunId,
    operation: OperationId,
) -> Result<Option<String>, StorageError> {
    if let Some(web) = web_source(tx, run)? {
        return Ok(Some(web));
    }
    let files: u32 = tx.query_row(
        &format!(
            "{ABOVE}, {TREE}
             SELECT count(DISTINCT path) FROM edits WHERE run_id IN tree AND state = 'written'
                 AND path != (SELECT path FROM edits WHERE operation_id = ?2)"
        ),
        params![run.to_string(), operation.to_string()],
        |row| row.get(0),
    )?;
    Ok((files >= MANY_FILES).then(|| format!("this task already changed {files} files")))
}

pub(super) fn add_risk(
    tx: &Tx<'_>,
    operation: OperationId,
    grown: &str,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE edits SET risk = coalesce(risk || '; ', '') || ?2
         WHERE operation_id = ?1 AND instr(coalesce(risk, ''), ?2) = 0",
        params![operation.to_string(), grown],
    )?;
    Ok(())
}

pub(super) fn authorize(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
    agent: &str,
) -> Result<Authorization, StorageError> {
    let run = execution.run;
    let permission = permission_of(tx, agent, Tool::EditFiles.name())?;
    let id = operation.to_string();
    let risk: Option<String> = tx.query_row(
        "SELECT risk FROM edits WHERE operation_id = ?1",
        [&id],
        |row| row.get(0),
    )?;
    let approved = tx
        .query_row(
            "SELECT status = 'allowed' FROM approvals
             WHERE operation_id = ?1 AND kind = 'permission'",
            [&id],
            |row| row.get::<_, bool>(0),
        )
        .optional()?
        .unwrap_or(false);
    if permission == Permission::Deny || (!approved && closed(tx, run)?.is_some()) {
        return Ok(Authorization::Denied);
    }
    let grown = match web_source(tx, run)? {
        Some(web) => Some(web),
        None if risk.is_none() => grown_risky(tx, run, operation)?,
        None => None,
    };
    if let Some(grown) = grown {
        add_risk(tx, operation, &grown)?;
    }
    notice::depend(tx, run, &grant_key(agent, Tool::EditFiles.name()))?;
    Ok(Authorization::Allowed)
}

pub(super) fn explained_by_user(
    tx: &Tx<'_>,
    operation: OperationId,
    happened: bool,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE edits SET state = ?2 WHERE operation_id = ?1",
        params![
            operation.to_string(),
            if happened { "written" } else { "dropped" }
        ],
    )?;
    Ok(())
}

fn root_of(config: &str) -> Result<PathBuf, StorageError> {
    Ok(serde_json::from_str::<RunConfig>(config)?.root)
}

impl Database {
    pub fn proposed(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        call: &str,
    ) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            Ok(tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM edits e
                     JOIN tool_operations o ON o.id = e.operation_id
                     WHERE o.invocation_id = ?1 AND o.call_id = ?2 AND o.superseded = 0)",
                params![invocation.to_string(), call],
                |row| row.get(0),
            )?)
        })
    }

    pub fn known_files(&mut self, execution: &Execution) -> Result<Known, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let read = Tool::ReadFile.name();
            let mut reads: Vec<(i64, String, String)> = attached(tx, execution.run)?
                .iter()
                .filter_map(|file| {
                    let (tool, arguments) = file.observed()?;
                    (tool == read).then(|| (0, arguments, file.content.clone()))
                })
                .collect();
            let mut statement = tx.prepare_cached(
                "SELECT rowid, arguments_json, outcome_json FROM tool_operations
                 WHERE task_id = ?1 AND tool = ?2 AND status = 'succeeded' AND superseded = 0
                 ORDER BY rowid",
            )?;
            let rows = statement.query_map(params![execution.task.to_string(), read], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
            })?;
            for row in rows {
                let (at, arguments, outcome) = row?;
                reads.push((at, arguments, serde_json::from_str(&outcome)?));
            }
            Ok(Known {
                reads,
                edits: own(tx, execution.run)?,
            })
        })
    }

    #[cfg(test)]
    pub fn start_edit(
        &mut self,
        execution: &Execution,
        operation: OperationId,
    ) -> Result<Change, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let found = begin(tx, operation)?;
            tx.execute(
                "UPDATE tool_operations SET effect = 'external' WHERE id = ?1",
                [operation.to_string()],
            )?;
            Ok(found)
        })
    }

    pub fn settle_edit(
        &mut self,
        operation: OperationId,
        outcome: Result<(), String>,
    ) -> Result<(), StorageError> {
        self.write(|tx| settle(tx, operation, &outcome))
    }

    pub fn retry_edit(&mut self, operation: OperationId) -> Result<(), StorageError> {
        self.write(|tx| {
            let id = operation.to_string();
            let retried = tx.execute(
                "UPDATE tool_operations SET effect = 'read_only' WHERE id = ?1
                     AND status = 'intent' AND superseded = 0",
                [&id],
            )?;
            if retried == 0 {
                let why = "Ren stopped before this change was made".to_owned();
                return settle(tx, operation, &Err(why));
            }
            tx.execute(
                "UPDATE edits SET state = 'proposed', written = NULL WHERE operation_id = ?1",
                [&id],
            )?;
            Ok(())
        })
    }

    pub fn open_edits(&self) -> Result<Vec<Open>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT e.*, r.config_json FROM edits e JOIN runs r ON r.id = e.run_id
             WHERE e.state IN ('writing', 'undoing') ORDER BY e.rowid",
        )?;
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(Open {
                operation: parse_id(row.get("operation_id")?)?,
                root: root_of(&row.get::<_, String>("config_json")?)?,
                change: change(row)?,
                undoing: row.get::<_, String>("state")? == "undoing",
            });
        }
        Ok(found)
    }

    pub fn edits_of(&self, run: RunId) -> Result<Vec<EditView>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT *, before_hash IS NULL AS creates FROM edits
             WHERE run_id = ?1 AND state IN ('written', 'undoing', 'undone')
             ORDER BY written, rowid LIMIT 500",
        )?;
        let mut rows = statement.query([run.to_string()])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.extend(listed(row)?);
        }
        Ok(found)
    }

    pub(super) fn diffs(&self, run: RunId) -> Result<Vec<DiffView>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT *, before_hash IS NULL AS creates FROM edits
             WHERE run_id = ?1 AND state IN ('written', 'undoing', 'undone')
             ORDER BY written, rowid LIMIT 50",
        )?;
        let mut rows = statement.query([run.to_string()])?;
        let (mut found, mut room) = (Vec::new(), SHOWN_DIFFS);
        while let Some(row) = rows.next()? {
            let diff: String = row.get("diff")?;
            let (Some(left), Some(edit)) = (room.checked_sub(diff.len()), listed(row)?) else {
                break;
            };
            room = left;
            found.push(DiffView {
                edit,
                first: row.get("first")?,
                diff,
            });
        }
        Ok(found)
    }

    pub fn diff(&self, operation: OperationId) -> Result<DiffView, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT *, before_hash IS NULL AS creates FROM edits WHERE operation_id = ?1",
        )?;
        let mut rows = statement.query([operation.to_string()])?;
        let missing = || StorageError::rejected(ErrorKind::NotFound, "no such file change");
        let row = rows.next()?.ok_or_else(missing)?;
        Ok(DiffView {
            edit: listed(row)?.ok_or_else(missing)?,
            first: row.get("first")?,
            diff: row.get("diff")?,
        })
    }

    pub fn conversation_of(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
    ) -> Result<SessionId, StorageError> {
        let agent = self.agent(workspace, agent)?.id;
        self.write(|tx| tx.session_of(agent))
    }

    pub fn undoable(&self, run: RunId) -> Result<Vec<Open>, StorageError> {
        if !is_terminal(self.run(run)?.status) {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "this task is still working; stop it first, then undo",
            ));
        }
        let mut statement = self.connection.prepare_cached(
            "SELECT e.*, r.config_json FROM edits e JOIN runs r ON r.id = e.run_id
             WHERE e.run_id = ?1 AND e.state = 'written' ORDER BY e.written DESC, e.rowid DESC",
        )?;
        let mut rows = statement.query([run.to_string()])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(Open {
                operation: parse_id(row.get("operation_id")?)?,
                root: root_of(&row.get::<_, String>("config_json")?)?,
                change: change(row)?,
                undoing: true,
            });
        }
        if found.is_empty() {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "this task has no file changes to undo",
            ));
        }
        Ok(found)
    }

    pub fn changed_later(&self, operation: OperationId) -> Result<Option<String>, StorageError> {
        let newer = self.connection.query_row(
            &format!(
                "SELECT r.input FROM edits mine
             JOIN runs m ON m.id = mine.run_id JOIN sessions s ON s.id = m.session_id
             JOIN agents a ON a.id = s.agent_id
             JOIN edits e ON e.path = mine.path AND e.run_id != mine.run_id
                 AND e.state = 'written' AND e.written > mine.written
             JOIN runs r ON r.id = e.run_id JOIN sessions t ON t.id = r.session_id
             JOIN agents b ON b.id = t.agent_id
             WHERE mine.operation_id = ?1 AND a.workspace_id = b.workspace_id AND {ON_DISK}
             ORDER BY e.written DESC LIMIT 1"
            ),
            [operation.to_string()],
            |row| row.get(0),
        );
        Ok(newer.optional()?)
    }

    pub fn start_undo(&mut self, operation: OperationId) -> Result<bool, StorageError> {
        self.write(|tx| {
            Ok(tx.execute(
                "UPDATE edits SET state = 'undoing' WHERE operation_id = ?1 AND state = 'written'",
                [operation.to_string()],
            )? == 1)
        })
    }

    pub fn settle_undo(&mut self, operation: OperationId, done: bool) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE edits SET state = ?2 WHERE operation_id = ?1 AND state = 'undoing'",
                params![
                    operation.to_string(),
                    if done { "undone" } else { "written" }
                ],
            )?;
            if !done {
                return Ok(());
            }
            let run: String = tx.query_row(
                "SELECT run_id FROM edits WHERE operation_id = ?1",
                [operation.to_string()],
                |row| row.get(0),
            )?;
            super::recall::take_back(tx, &run)?;
            if tx.execute("DELETE FROM kept WHERE run_id = ?1", [&run])? > 0 {
                tx.event(protocol::EventKind::KeptChanged {
                    run: super::parse_id(run)?,
                })?;
            }
            Ok(())
        })
    }

    pub fn latest_edits(&self, workspace: WorkspaceId) -> Result<Vec<Latest>, StorageError> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT e.path, e.after_hash, a.name, max(e.written) FROM edits e
             JOIN runs r ON r.id = e.run_id JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id
             WHERE e.state = 'written' AND a.workspace_id = ?1 AND {ON_DISK}
             GROUP BY e.path ORDER BY max(e.written) DESC LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![workspace.to_string(), RECENT], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?))
        })?;
        rows.map(|row| {
            let (path, after, name) = row?;
            Ok(Latest {
                path,
                after,
                agent: name
                    .clone()
                    .try_into()
                    .map_err(|_| StorageError::Value(name))?,
            })
        })
        .collect()
    }
}

pub(super) fn begin(tx: &Tx<'_>, operation: OperationId) -> Result<Change, StorageError> {
    let id = operation.to_string();
    let started = tx.execute(
        "UPDATE edits SET state = 'writing',
             written = (SELECT max(rowid) FROM tool_operations)
         WHERE operation_id = ?1 AND state = 'proposed' AND EXISTS
             (SELECT 1 FROM tool_operations WHERE id = ?1 AND status = 'intent'
                  AND superseded = 0)",
        [&id],
    )?;
    if started != 1 {
        return Err(StorageError::Superseded);
    }
    Ok(tx.query_row("SELECT * FROM edits WHERE operation_id = ?1", [&id], change)?)
}

pub(super) fn settle(
    tx: &Tx<'_>,
    operation: OperationId,
    outcome: &Result<(), String>,
) -> Result<(), StorageError> {
    let id = operation.to_string();
    let found = tx
        .query_row(
            "SELECT e.run_id, r.session_id, o.call_id, o.superseded, e.path, e.first, e.added,
                    e.removed, e.before_hash IS NULL, substr(e.after_hash, 1, 8), e.moved_from
             FROM edits e JOIN tool_operations o ON o.id = e.operation_id
             JOIN runs r ON r.id = e.run_id
             WHERE e.operation_id = ?1 AND e.state = 'writing'",
            [&id],
            |row| {
                let (path, first): (String, i64) = (row.get(4)?, row.get(5)?);
                let (added, removed): (i64, i64) = (row.get(6)?, row.get(7)?);
                let did = if row.get(8)? { "created" } else { "changed" };
                let version: String = row.get(9)?;
                let from: Option<String> = row.get(10)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    match from {
                        Some(from) => format!("moved {from} to {path}"),
                        None if version.is_empty() => format!("deleted {path}"),
                        None => format!(
                            "{did} {path} near line {first}: +{added} -{removed}, now {version}"
                        ),
                    },
                ))
            },
        )
        .optional()?;
    let Some((run, session, call, superseded, done)) = found else {
        return Ok(());
    };
    let run: RunId = parse_id(run)?;
    let succeeded = outcome.is_ok();
    let output = match outcome {
        Ok(()) => done,
        Err(why) => format!("error: nothing was changed: {why}"),
    };
    tx.execute(
        "UPDATE edits SET state = ?2 WHERE operation_id = ?1",
        params![id, if succeeded { "written" } else { "dropped" }],
    )?;
    if superseded || is_terminal(run_status(tx, run)?) {
        tx.execute(
            "UPDATE tool_operations SET status = ?2, outcome_json = ?3 WHERE id = ?1",
            params![
                id,
                if succeeded { "succeeded" } else { "failed" },
                serde_json::to_string(&output)?
            ],
        )?;
        return Ok(());
    }
    tx.execute(
        "UPDATE approvals SET status = 'resolved' WHERE operation_id = ?1 AND status = 'pending'",
        [&id],
    )?;
    answer_call(tx, run, &session, &id, &call, succeeded, &output)?;
    unblock(tx, run)
}

impl Open {
    pub(crate) fn standing(&self, data_dir: &std::path::Path) -> Result<Standing, String> {
        let sandbox = Sandbox::new(self.root.clone(), data_dir.to_owned());
        let (before, after) = (self.change.before.as_deref(), Some(&*self.change.after));
        let (from, to) = if self.undoing {
            (after, before)
        } else {
            (before, after)
        };
        let spare = temporary(&self.operation.to_string());
        sandbox.standing(&self.change.path, from, to, &spare)
    }
}

impl Database {
    pub(crate) fn reconcile_edit(
        &mut self,
        open: &Open,
        standing: Standing,
    ) -> Result<(), StorageError> {
        if open.undoing {
            return self.settle_undo(open.operation, standing == Standing::After);
        }
        match standing {
            Standing::After => self.settle_edit(open.operation, Ok(())),
            Standing::Before => self.retry_edit(open.operation),
            Standing::Changed => self.settle_edit(
                open.operation,
                Err("the file was changed at the same moment; read it again".to_owned()),
            ),
            Standing::Unknown => self.write(|tx| {
                tx.execute(
                    "UPDATE edits SET state = 'dropped' WHERE operation_id = ?1",
                    [open.operation.to_string()],
                )?;
                Ok(())
            }),
        }
    }
}
