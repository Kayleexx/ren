use super::{
    Database, Execution, StorageError, Tx,
    edits::ABOVE,
    execution::{accept_response, owned},
    parse_id,
    policy::enforce_in,
};
use crate::{
    check::{Edited, Ran},
    model::ModelResponse,
    tool::Overrides,
};
use protocol::{CheckView, ErrorKind, InvocationId, RunId, WorkspaceId};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

const MAX_COMMAND: usize = 500;

const SAME: &str = "WITH RECURSIVE same (id) AS (SELECT ?1 UNION
        SELECT r.continues FROM runs r JOIN same s ON r.id = s.id WHERE r.continues IS NOT NULL)";

const MINE: &str = "WITH RECURSIVE same (id) AS (SELECT ?1 UNION
        SELECT r.continues FROM runs r JOIN same s ON r.id = s.id WHERE r.continues IS NOT NULL),
    mine (id) AS (SELECT id FROM same UNION
        SELECT r.id FROM runs r JOIN mine m ON r.parent_run = m.id)";

const CHECKABLE: &str =
    "SELECT (SELECT command FROM test_commands WHERE workspace_id = a.workspace_id)
    FROM runs r JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
    WHERE r.id = ?1 AND (r.parent_run IS NULL
        OR EXISTS (SELECT 1 FROM runs p WHERE p.id = r.parent_run AND p.asked = 1))";

#[derive(Debug)]
pub(crate) struct Due {
    pub command: Option<String>,
    pub goal: String,
    pub also: Vec<(String, String)>,
    pub before: Option<Ran>,
    pub edits: Vec<Edited>,
    pub base: Overrides,
    pub tries: u32,
    pub written: i64,
    pub undone: Vec<String>,
}

const SHOWN_OUTPUT: usize = 16 * 1024;
const MAX_NAMED: u32 = 4;

fn root_of(tx: &Tx<'_>, run: RunId) -> Result<RunId, StorageError> {
    let root: String = tx.query_row(
        &format!("{ABOVE} SELECT id FROM above WHERE parent IS NULL"),
        [run.to_string()],
        |row| row.get(0),
    )?;
    parse_id(root)
}

fn approved(
    tx: &Tx<'_>,
    run: RunId,
    found: Option<&str>,
) -> Result<Option<Option<String>>, StorageError> {
    Ok(tx
        .query_row(CHECKABLE, [run.to_string()], |row| {
            row.get::<_, Option<String>>(0)
        })
        .optional()?
        .map(|set| set.or_else(|| found.map(str::to_owned))))
}

fn record(
    tx: &Tx<'_>,
    run: RunId,
    written: i64,
    view: &CheckView,
    ran: &Ran,
    told: Option<(i64, &str)>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO task_checks
             (run_id, place, command, ran_json, view_json, written, after_seq, feedback)
         VALUES (?1, (SELECT coalesce(max(place), 0) + 1 FROM task_checks WHERE run_id = ?1),
             ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run.to_string(),
            view.command,
            serde_json::to_string(ran)?,
            serde_json::to_string(view)?,
            written,
            told.map(|(seq, _)| seq),
            told.map(|(_, text)| text),
        ],
    )?;
    Ok(())
}

pub(super) const STALE: &str = "EXISTS (SELECT 1 FROM draft_runs x JOIN drafts h
             ON h.id = x.draft_id WHERE x.run_id = c.run_id AND h.hash IS NOT NULL
             AND h.hash IS NOT json_extract(c.ran_json, '$.draft'))";

pub(super) fn tested(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id
             JOIN test_commands t ON t.workspace_id = a.workspace_id WHERE r.id = ?1)",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

pub(super) fn passes(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx
        .query_row(
            &format!(
                "SELECT json_extract(c.view_json, '$.result') = 'passed' AND NOT {STALE}
                 FROM task_checks c WHERE c.run_id = ?1 AND c.view_json IS NOT NULL
                 ORDER BY c.place DESC LIMIT 1"
            ),
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

pub(super) fn feedback(tx: &Tx<'_>, run: RunId) -> Result<Vec<(i64, String)>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT after_seq, feedback FROM task_checks
         WHERE run_id = ?1 AND feedback IS NOT NULL ORDER BY place",
    )?;
    let found = statement
        .query_map([run.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

impl Database {
    pub(super) fn test_output(&self, run: RunId) -> Result<Option<String>, StorageError> {
        let output: Option<Option<String>> = self
            .connection
            .prepare_cached(
                "SELECT json_extract(ran_json, '$.output') FROM task_checks
                 WHERE run_id = ?1 AND view_json IS NOT NULL ORDER BY place DESC LIMIT 1",
            )?
            .query_row([run.to_string()], |row| row.get(0))
            .optional()?;
        Ok(output
            .flatten()
            .filter(|output| !output.trim().is_empty())
            .map(|output| {
                let from = output.len().saturating_sub(SHOWN_OUTPUT);
                output[output.ceil_char_boundary(from)..].to_owned()
            }))
    }

    pub fn set_test_command(
        &mut self,
        workspace: WorkspaceId,
        command: Option<&str>,
    ) -> Result<(), StorageError> {
        let command = command.map(str::trim).filter(|command| !command.is_empty());
        if command.is_some_and(|c| c.len() > MAX_COMMAND || c.contains(char::is_control)) {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "a test command is one line of at most 500 bytes",
            ));
        }
        self.write(|tx| {
            let workspace = workspace.to_string();
            match command.map(|command| (command, protocol::named_test(command))) {
                None => {
                    for table in ["test_commands", "test_named"] {
                        tx.execute(
                            &format!("DELETE FROM {table} WHERE workspace_id = ?1"),
                            [&workspace],
                        )?;
                    }
                }
                Some((_, Some((name, "")))) => {
                    tx.execute(
                        "DELETE FROM test_named WHERE workspace_id = ?1 AND name = ?2",
                        params![workspace, name],
                    )?;
                }
                Some((_, Some((name, command)))) => {
                    let (main, others): (bool, u32) = tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM test_commands WHERE workspace_id = ?1),
                             (SELECT count(*) FROM test_named
                                  WHERE workspace_id = ?1 AND name <> ?2)",
                        params![workspace, name],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )?;
                    let refused = |why| Err(StorageError::rejected(ErrorKind::InvalidInput, why));
                    if !main {
                        return refused("set the main test command first, then name more");
                    }
                    if others >= MAX_NAMED {
                        return refused("at most 4 named test commands");
                    }
                    tx.execute(
                        "INSERT INTO test_named VALUES (?1, ?2, ?3)
                         ON CONFLICT (workspace_id, name) DO UPDATE SET command = ?3",
                        params![workspace, name, command],
                    )?;
                }
                Some((command, None)) => {
                    tx.execute(
                        "INSERT INTO test_commands VALUES (?1, ?2)
                         ON CONFLICT (workspace_id) DO UPDATE SET command = ?2",
                        params![workspace, command],
                    )?;
                }
            }
            tx.execute(
                "UPDATE drafts SET hash = '' WHERE state = 'open' AND session_id IN
                     (SELECT s.id FROM sessions s JOIN agents a ON a.id = s.agent_id
                      WHERE a.workspace_id = ?1)",
                [&workspace],
            )?;
            Ok(())
        })
    }

    pub(crate) fn record_applied(
        &mut self,
        run: RunId,
        view: &CheckView,
        ran: &Ran,
    ) -> Result<(), StorageError> {
        self.write(|tx| record(tx, run, 0, view, ran, None))
    }

    pub(crate) fn baseline_due(
        &mut self,
        execution: &Execution,
        found: Option<&str>,
    ) -> Result<Option<String>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let root = root_of(tx, execution.run)?;
            let Some(command) = approved(tx, root, found)?.flatten() else {
                return Ok(None);
            };
            let done: bool = tx.query_row(
                &format!(
                    "{MINE} SELECT EXISTS (SELECT 1 FROM edits e JOIN mine ON mine.id = e.run_id
                             WHERE e.state IN ('writing', 'written', 'undoing', 'undone'))
                         OR EXISTS (SELECT 1 FROM task_checks c JOIN same ON same.id = c.run_id
                             WHERE c.place = 0 AND c.command = ?2)"
                ),
                params![root.to_string(), command],
                |row| row.get(0),
            )?;
            Ok((!done).then_some(command))
        })
    }

    pub(crate) fn record_baseline(
        &mut self,
        execution: &Execution,
        command: &str,
        ran: &Ran,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            tx.execute(
                "INSERT OR REPLACE INTO task_checks (run_id, place, command, ran_json)
                 VALUES (?1, 0, ?2, ?3)",
                params![
                    root_of(tx, execution.run)?.to_string(),
                    command,
                    serde_json::to_string(ran)?
                ],
            )?;
            Ok(())
        })
    }

    pub(crate) fn check_due(
        &mut self,
        execution: &Execution,
        found: Option<&str>,
    ) -> Result<Option<Due>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let run = execution.run.to_string();
            let root = root_of(tx, execution.run)?.to_string();
            let Some(command) = approved(tx, execution.run, found)? else {
                return Ok(None);
            };
            let recorded = command.clone().unwrap_or_default();
            let (written, checked, tries): (Option<i64>, Option<i64>, u32) = tx.query_row(
                "SELECT (SELECT max(written) FROM edits WHERE state = 'written'
                         AND (run_id = ?1 OR draft_id IN (SELECT d.id FROM drafts d
                             JOIN runs r ON r.session_id = d.session_id
                             WHERE r.id = ?3 AND d.state = 'open'))),
                     (SELECT max(written) FROM task_checks
                          WHERE run_id = ?1 AND place > 0 AND command = ?2),
                     (SELECT count(*) FROM task_checks
                          WHERE run_id = ?1 AND feedback IS NOT NULL)",
                params![run, recorded, root],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?;
            let changed: bool = tx.query_row(
                &format!(
                    "{MINE} SELECT EXISTS (SELECT 1 FROM edits
                         WHERE state = 'written' AND run_id IN mine)"
                ),
                [&run],
                |row| row.get(0),
            )?;
            let due = |at: &i64| changed && checked.is_none_or(|was| *at > was);
            let Some(written) = written.filter(due) else {
                return Ok(None);
            };
            let before: Option<String> = tx
                .query_row(
                    &format!(
                        "{SAME} SELECT c.ran_json FROM task_checks c JOIN same ON same.id = c.run_id
                         WHERE c.place = 0 AND c.command = ?2 LIMIT 1"
                    ),
                    params![root, recorded],
                    |row| row.get(0),
                )
                .optional()?;
            let goal: String = tx.query_row(
                &format!(
                    "{SAME} SELECT coalesce(group_concat(goal, char(10)), '') FROM objectives
                         WHERE run_id IN same AND goal != 'continue'"
                ),
                [&root],
                |row| row.get(0),
            )?;
            let draft = "(SELECT d.id FROM drafts d JOIN draft_runs x ON x.draft_id = d.id
                 WHERE x.run_id IN same AND d.state = 'open'
                 UNION SELECT d.id FROM drafts d JOIN runs r ON r.session_id = d.session_id
                 WHERE r.id = ?2 AND d.state = 'open')";
            let mut statement = tx.prepare_cached(&format!(
                "{MINE}
                 SELECT e.path, e.before_hash IS NULL OR e.moved_from IS NOT NULL, e.diff,
                     e.written, e.rowid AS at
                 FROM edits e WHERE e.state = 'written'
                     AND (e.run_id IN mine OR e.draft_id IN {draft})
                     AND NOT EXISTS (SELECT 1 FROM draft_files f WHERE f.draft_id = e.draft_id
                         AND f.path = e.path AND f.base IS f.content)
                 UNION ALL SELECT e.moved_from, 0, '', e.written, e.rowid
                 FROM edits e WHERE e.state = 'written' AND e.moved_from IS NOT NULL
                     AND (e.run_id IN mine OR e.draft_id IN {draft})
                 ORDER BY 4, 5"
            ))?;
            let edits = statement
                .query_map([&run, &root], |row| {
                    Ok(Edited {
                        path: row.get(0)?,
                        created: row.get(1)?,
                        diff: row.get(2)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut statement = tx.prepare_cached(&format!(
                "{SAME} SELECT f.path, f.base FROM draft_files f WHERE f.draft_id IN {draft}"
            ))?;
            let base = statement
                .query_map([&run, &root], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            let mut hashes: BTreeMap<String, (Option<String>, Option<String>)> = BTreeMap::new();
            if tries > 0 {
                let mut statement = tx.prepare_cached(&format!(
                    "{MINE} SELECT e.path, e.before_hash, e.after_hash FROM edits e
                     WHERE e.state = 'written' AND e.moved_from IS NULL AND e.run_id IN mine
                     ORDER BY e.rowid"
                ))?;
                let mut rows = statement.query([&run])?;
                while let Some(row) = rows.next()? {
                    let after: Option<String> = row.get(2)?;
                    hashes.entry(row.get(0)?).or_insert((row.get(1)?, None)).1 = after;
                }
            }
            let undone = hashes
                .into_iter()
                .filter(|(_, (first, last))| first == last)
                .map(|(path, _)| path)
                .collect();
            let mut statement = tx.prepare_cached(
                "SELECT n.name, n.command FROM runs r JOIN sessions s ON s.id = r.session_id
                     JOIN agents a ON a.id = s.agent_id
                     JOIN test_named n ON n.workspace_id = a.workspace_id
                 WHERE r.id = ?1 ORDER BY n.name",
            )?;
            let also = statement
                .query_map([&run], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<Result<_, _>>()?;
            Ok(Some(Due {
                also,
                undone,
                command,
                goal,
                before: before.and_then(|json| serde_json::from_str(&json).ok()),
                edits,
                base,
                tries,
                written,
            }))
        })
    }

    pub(crate) fn record_task_check(
        &mut self,
        execution: &Execution,
        written: i64,
        view: &CheckView,
        ran: &Ran,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            record(tx, execution.run, written, view, ran, None)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_failed(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
        written: i64,
        view: &CheckView,
        ran: &Ran,
        told: &str,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if enforce_in(tx, execution.run)? {
                return Ok(());
            }
            accept_response(tx, execution, invocation, response)?;
            let seq: i64 = tx.query_row(
                "SELECT max(seq) FROM session_messages WHERE session_id = ?1",
                [execution.session.to_string()],
                |row| row.get(0),
            )?;
            record(tx, execution.run, written, view, ran, Some((seq, told)))
        })
    }
}
