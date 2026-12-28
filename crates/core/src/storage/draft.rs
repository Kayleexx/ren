use super::{
    Database, Execution, RunConfig, StorageError, Tx,
    decisions::{self, Proof},
    edits,
    execution::{owned, settle_tool},
    objective::PARTS_LEFT,
    parse_id,
    policy::permission_of,
};
use crate::tool::{CHANGED, Change, Overrides, Taken, Tool, digest};
use protocol::{CheckResult, DraftState, OperationId, Permission, RunId, WorkspaceId};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::PathBuf;

#[derive(Clone, Debug)]
pub struct Drafted {
    pub path: String,
    pub base: Option<Vec<u8>>,
    pub content: Option<Vec<u8>>,
    pub risk: Option<String>,
    pub was: Option<Vec<u8>>,
    pub put: Option<Vec<u8>>,
    pub step: Option<String>,
    pub from: Option<String>,
}

pub(crate) struct Finished<'a> {
    pub call_id: &'a str,
    pub succeeded: bool,
    pub output: &'a str,
    pub files: &'a [Taken],
    pub proof: Option<Proof>,
}

#[derive(Clone, Debug)]
pub struct Draft {
    pub id: String,
    pub state: DraftState,
    pub root: PathBuf,
    pub held: bool,
    pub undoing: bool,
}

#[derive(Clone, Debug)]
pub struct DraftStep {
    pub path: String,
    pub was: Option<Vec<u8>>,
    pub put: Option<Vec<u8>>,
}

const ROOT_SESSION: &str = "WITH RECURSIVE up (id, parent, session) AS (
         SELECT id, parent_run, session_id FROM runs WHERE id = ?1
         UNION ALL SELECT r.id, r.parent_run, r.session_id FROM runs r JOIN up u ON r.id = u.parent)
     SELECT session FROM up WHERE parent IS NULL";

pub(super) fn state(name: &str) -> DraftState {
    match name {
        "applied" | "undoing" => DraftState::Applied,
        "undone" => DraftState::Undone,
        "discarded" => DraftState::Discarded,
        _ => DraftState::Open,
    }
}

fn read(connection: &Connection, id: &str) -> Result<Draft, StorageError> {
    Ok(connection.query_row(
        "SELECT state, root, held FROM drafts WHERE id = ?1",
        [id],
        |row| {
            let named: String = row.get(0)?;
            Ok(Draft {
                id: id.to_owned(),
                state: state(&named),
                undoing: named == "undoing",
                root: PathBuf::from(row.get::<_, String>(1)?),
                held: row.get(2)?,
            })
        },
    )?)
}

fn open_of(connection: &Connection, run: RunId) -> Result<Option<String>, StorageError> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT id FROM drafts WHERE state = 'open' AND session_id = ({ROOT_SESSION})"
            ),
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?)
}

impl Database {
    pub fn draft_of(&self, run: RunId) -> Result<Option<Draft>, StorageError> {
        let id: Option<String> = self
            .connection
            .query_row(
                "SELECT draft_id FROM draft_runs WHERE run_id = ?1",
                [run.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        id.map(|id| read(&self.connection, &id)).transpose()
    }

    pub fn draft_files(&self, draft: &str) -> Result<Vec<Drafted>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT path, base, content, risk, was, put, step,
                 (SELECT moved_from FROM edits e WHERE e.draft_id = f.draft_id AND e.path = f.path
                     AND e.moved_from IS NOT NULL ORDER BY e.rowid DESC LIMIT 1)
             FROM draft_files f WHERE draft_id = ?1 ORDER BY path",
        )?;
        let found = statement
            .query_map([draft], |row| {
                Ok(Drafted {
                    path: row.get(0)?,
                    base: row.get(1)?,
                    content: row.get(2)?,
                    risk: row.get(3)?,
                    was: row.get(4)?,
                    put: row.get(5)?,
                    step: row.get(6)?,
                    from: row.get(7)?,
                })
            })?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }

    pub fn draft_layer(&self, run: RunId) -> Result<Overrides, StorageError> {
        let Some(draft) = open_of(&self.connection, run)? else {
            return Ok(Vec::new());
        };
        Ok(self
            .draft_files(&draft)?
            .into_iter()
            .map(|file| (file.path, file.content))
            .collect())
    }

    pub fn draft_edit(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        disk: Option<Vec<u8>>,
        moved: Option<Vec<u8>>,
    ) -> Result<Option<Overrides>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let change = edits::begin(tx, operation)?;
            let draft = opened(tx, execution, operation)?;
            let outcome = put_change(tx, &draft, operation, &change, (disk, moved))?;
            if outcome.is_ok() {
                shown(tx, execution.run, &draft)?;
            }
            let made = outcome.as_ref().ok().cloned();
            edits::settle(tx, operation, &outcome.map(drop))?;
            Ok(made)
        })
    }

    pub fn keeps_changes(&self, run: RunId) -> Result<bool, StorageError> {
        let agent: String = self.connection.query_row(
            "SELECT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [run.to_string()],
            |row| row.get(0),
        )?;
        let permission = permission_of(&self.connection, &agent, Tool::EditFiles.name())?;
        Ok(permission != Permission::Deny && edits::closed(&self.connection, run)?.is_none())
    }

    pub(crate) fn draft_command(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        finished: Finished<'_>,
    ) -> Result<Overrides, StorageError> {
        let Finished {
            call_id,
            succeeded,
            output,
            files,
            proof,
        } = finished;
        self.write(|tx| {
            owned(tx, execution)?;
            if let Some(proof) = &proof {
                decisions::prove(tx, execution.run, operation, proof)?;
            }
            let mut said = output.to_owned();
            let mut kept = Vec::new();
            if !files.is_empty() {
                let draft = opened(tx, execution, operation)?;
                for file in files {
                    match beside(tx, &draft, file)? {
                        Some(file) => {
                            put_file(tx, &draft, execution.run, operation, &file)?;
                            kept.push(file);
                        }
                        None => said.push_str(&format!(
                            "\n[not kept: {} was changed by another agent meanwhile; \
                             read it and run again]",
                            file.path
                        )),
                    }
                }
                if let Some(grown) = edits::grown_risky(tx, execution.run, operation)? {
                    let id = operation.to_string();
                    tx.execute(
                        "UPDATE draft_files SET risk = coalesce(risk, ?3) WHERE draft_id = ?1
                             AND path IN (SELECT path FROM edits WHERE operation_id = ?2)",
                        params![draft, id, grown],
                    )?;
                    edits::add_risk(tx, operation, &grown)?;
                }
                shown(tx, execution.run, &draft)?;
            }
            settle_tool(tx, execution, operation, call_id, succeeded, &said)?;
            Ok(kept
                .into_iter()
                .map(|file| (file.path, file.content))
                .collect())
        })
    }

    pub fn hold_draft(&mut self, draft: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute("UPDATE drafts SET held = 1 WHERE id = ?1", [draft])?;
            Ok(())
        })
    }

    pub fn helper_unfinished(&self, run: RunId) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "WITH RECURSIVE below (id) AS (SELECT id FROM runs WHERE parent_run = ?1
                 UNION ALL SELECT r.id FROM runs r JOIN below b ON r.parent_run = b.id)
             SELECT EXISTS (SELECT 1 FROM below CROSS JOIN runs r ON r.id = below.id
                 WHERE r.status IN ('failed', 'cancelled'))",
            [run.to_string()],
            |row| row.get(0),
        )?)
    }

    pub fn answers_for(&self, run: RunId) -> Result<Option<RunId>, StorageError> {
        let parent: Option<(String, bool)> = self
            .connection
            .query_row(
                "SELECT p.id, p.asked FROM runs c JOIN runs p ON p.id = c.parent_run
                 WHERE c.id = ?1",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        match parent {
            None => Ok(Some(run)),
            Some((parent, true)) => parse_id(parent).map(Some),
            Some((_, false)) => Ok(None),
        }
    }

    pub fn applies_itself(&mut self, run: RunId, bypass: bool) -> Result<bool, StorageError> {
        let yours: bool = self.connection.query_row(
            "WITH RECURSIVE tree (id) AS (SELECT ?1
                 UNION ALL SELECT r.id FROM runs r JOIN tree u ON r.parent_run = u.id)
             SELECT EXISTS (SELECT 1 FROM tree CROSS JOIN tasks t ON t.run_id = tree.id
                 CROSS JOIN tool_operations o ON o.task_id = t.id
                 WHERE instr(o.outcome_json, ?2) > 0)",
            params![run.to_string(), CHANGED],
            |row| row.get(0),
        )?;
        let (agent, goal, continued): (String, Option<bool>, bool) = self.connection.query_row(
            "SELECT s.agent_id, (SELECT edits FROM objectives WHERE run_id = r.id),
                 r.continues IS NOT NULL
             FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let permission = permission_of(&self.connection, &agent, Tool::EditFiles.name())?;
        let halted = self.helper_unfinished(run)?
            && self
                .run(run)?
                .check
                .is_none_or(|check| check.result != CheckResult::Passed);
        let allowed = (bypass && !continued)
            || (!yours && (permission == Permission::Allow || goal == Some(true)));
        let checked = goal.is_none()
            || self
                .run(run)?
                .check
                .is_none_or(|check| check.result == CheckResult::Passed)
                && self.write(|tx| super::objective::unmet(tx, run))? != PARTS_LEFT;
        Ok(permission != Permission::Deny && allowed && checked && (bypass || !halted))
    }

    pub fn drop_draft(&mut self, draft: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            for sql in [
                "UPDATE edits SET state = 'dropped' WHERE draft_id = ?1",
                "DELETE FROM draft_files WHERE draft_id = ?1",
                "DELETE FROM draft_runs WHERE draft_id = ?1",
                "DELETE FROM drafts WHERE id = ?1 AND state = 'open'",
            ] {
                tx.execute(sql, [draft])?;
            }
            Ok(())
        })
    }

    pub fn draft_busy(&self, draft: &str) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs r JOIN drafts d ON d.session_id = r.session_id
                 WHERE d.id = ?1 AND r.status IN ('queued', 'running', 'waiting'))",
            [draft],
            |row| row.get(0),
        )?)
    }

    pub fn journal(
        &mut self,
        draft: &str,
        undoing: bool,
        steps: &[DraftStep],
    ) -> Result<bool, StorageError> {
        self.write(|tx| {
            let (from, to) = match undoing {
                true => ("applied", "undoing"),
                false => ("open", "applying"),
            };
            let moved = tx.execute(
                "UPDATE drafts SET state = ?3 WHERE id = ?1 AND state = ?2",
                params![draft, from, to],
            )?;
            if moved != 1 {
                return Ok(false);
            }
            tx.execute(
                "UPDATE draft_files SET step = NULL WHERE draft_id = ?1",
                [draft],
            )?;
            for step in steps {
                tx.execute(
                    "UPDATE draft_files SET was = ?3, put = ?4, step = 'pending'
                     WHERE draft_id = ?1 AND path = ?2",
                    params![draft, step.path, step.was, step.put],
                )?;
            }
            Ok(true)
        })
    }

    pub fn rewrote(&mut self, draft: &str, step: &DraftStep) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE draft_files SET was = ?3, put = ?4 WHERE draft_id = ?1 AND path = ?2",
                params![draft, step.path, step.was, step.put],
            )?;
            Ok(())
        })
    }

    pub fn stepped(&mut self, draft: &str, path: &str, done: bool) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE draft_files SET step = ?3 WHERE draft_id = ?1 AND path = ?2",
                params![draft, path, if done { "done" } else { "left" }],
            )?;
            Ok(())
        })
    }

    pub fn finish_journal(&mut self, draft: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            let undoing: bool = tx.query_row(
                "SELECT state = 'undoing' FROM drafts WHERE id = ?1",
                [draft],
                |row| row.get(0),
            )?;
            if undoing {
                tx.execute(
                    "UPDATE edits SET state = 'undone' WHERE state = 'written' AND draft_id = ?1
                         AND path IN (SELECT path FROM draft_files
                             WHERE draft_id = ?1 AND step = 'done')",
                    [draft],
                )?;
                tx.execute(
                    "UPDATE draft_files SET step = NULL WHERE draft_id = ?1 AND step = 'done'",
                    [draft],
                )?;
                tx.execute(
                    "UPDATE draft_files SET was = put, put = was, step = 'done'
                     WHERE draft_id = ?1 AND step = 'left'",
                    [draft],
                )?;
                for run in runs_of(tx, draft)? {
                    super::recall::take_back(tx, &run)?;
                    if tx.execute("DELETE FROM kept WHERE run_id = ?1", [&run])? > 0 {
                        tx.event(protocol::EventKind::KeptChanged {
                            run: parse_id(run)?,
                        })?;
                    }
                }
            }
            let (done, left): (bool, bool) = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM draft_files WHERE draft_id = ?1 AND step = 'done'),
                     EXISTS (SELECT 1 FROM draft_files WHERE draft_id = ?1 AND step = 'left')",
                [draft],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            let to = match (undoing, done) {
                (true, true) => "applied",
                (true, false) => "undone",
                (false, false) if left => "open",
                (false, _) => "applied",
            };
            if !undoing && to == "applied" {
                tx.execute(
                    "UPDATE edits SET moved_from = NULL WHERE draft_id = ?1 AND moved_from IN
                         (SELECT path FROM draft_files WHERE draft_id = ?1 AND step = 'left')",
                    [draft],
                )?;
                tx.execute(
                    "WITH done AS (SELECT path FROM draft_files
                         WHERE draft_id = ?1 AND step = 'done')
                     UPDATE edits SET state = 'dropped' WHERE draft_id = ?1 AND state = 'written'
                         AND path NOT IN done AND coalesce(moved_from, '') NOT IN done",
                    [draft],
                )?;
            }
            tx.execute(
                "UPDATE drafts SET state = ?2 WHERE id = ?1",
                params![draft, to],
            )?;
            drafted(tx, draft)
        })
    }

    pub fn later_draft(&self, draft: &str, path: &str) -> Result<Option<String>, StorageError> {
        Ok(self
            .connection
            .query_row(
                "SELECT r.input FROM drafts d JOIN draft_files f ON f.draft_id = d.id
                 JOIN draft_runs x ON x.draft_id = d.id JOIN runs r ON r.id = x.run_id
                 WHERE d.state = 'applied' AND f.path = ?2 AND f.step = 'done'
                     AND d.rowid > (SELECT rowid FROM drafts WHERE id = ?1)
                 ORDER BY d.rowid DESC, x.rowid DESC LIMIT 1",
                [draft, path],
                |row| row.get(0),
            )
            .optional()?)
    }

    pub fn discard_draft(&mut self, draft: &str) -> Result<bool, StorageError> {
        self.write(|tx| {
            let discarded = tx.execute(
                "UPDATE drafts SET state = 'discarded' WHERE id = ?1 AND state = 'open'",
                [draft],
            )?;
            if discarded == 1 {
                tx.execute(
                    "UPDATE edits SET state = 'dropped' WHERE draft_id = ?1 AND state = 'written'",
                    [draft],
                )?;
                drafted(tx, draft)?;
            }
            Ok(discarded == 1)
        })
    }

    pub fn unfinished_drafts(&self) -> Result<Vec<Draft>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM drafts WHERE state IN ('applying', 'undoing')")?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.iter().map(|id| read(&self.connection, id)).collect()
    }

    pub(super) fn reviews(&self, workspace: WorkspaceId) -> Result<Vec<RunId>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT (SELECT r.run_id FROM draft_runs r WHERE r.draft_id = d.id
                     ORDER BY r.rowid DESC LIMIT 1)
             FROM drafts d JOIN sessions s ON s.id = d.session_id JOIN agents a ON a.id = s.agent_id
             WHERE d.state = 'open' AND a.workspace_id = ?1
                 AND NOT EXISTS (SELECT 1 FROM runs b WHERE b.session_id = d.session_id
                     AND b.status IN ('queued', 'running', 'waiting'))",
        )?;
        let rows = statement
            .query_map([workspace.to_string()], |row| {
                row.get::<_, Option<String>>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().flatten().map(parse_id).collect()
    }
}

fn shown(tx: &Tx<'_>, run: RunId, draft: &str) -> Result<(), StorageError> {
    tx.execute(
        &format!(
            "{} INSERT OR IGNORE INTO draft_runs (run_id, draft_id)
             SELECT id, ?2 FROM above WHERE parent IS NULL",
            edits::ABOVE
        ),
        params![run.to_string(), draft],
    )?;
    Ok(())
}

fn opened(
    tx: &Tx<'_>,
    execution: &Execution,
    operation: OperationId,
) -> Result<String, StorageError> {
    if let Some(draft) = open_of(tx, execution.run)? {
        return Ok(draft);
    }
    let session: String =
        tx.query_row(ROOT_SESSION, [execution.run.to_string()], |row| row.get(0))?;
    let id = operation.to_string();
    let config: RunConfig = execution.config.clone();
    let root = config.root.to_string_lossy().into_owned();
    tx.execute(
        "INSERT INTO drafts (id, session_id, root) VALUES (?1, ?2, ?3)",
        params![id, session, root],
    )?;
    Ok(id)
}

fn beside(tx: &Tx<'_>, draft: &str, file: &Taken) -> Result<Option<Taken>, StorageError> {
    let held: Option<Option<Vec<u8>>> = tx
        .query_row(
            "SELECT content FROM draft_files WHERE draft_id = ?1 AND path = ?2",
            params![draft, file.path],
            |row| row.get(0),
        )
        .optional()?;
    let now = held.unwrap_or_else(|| file.base.clone());
    if now == file.before {
        return Ok(Some(file.clone()));
    }
    let (Some(before), Some(now), Some(content)) = (&file.before, &now, &file.content) else {
        return Ok(None);
    };
    Ok(diffy::merge_bytes(before, content, now)
        .ok()
        .map(|merged| Taken {
            before: Some(now.clone()),
            content: Some(merged),
            ..file.clone()
        }))
}

fn put_file(
    tx: &Tx<'_>,
    draft: &str,
    run: RunId,
    operation: OperationId,
    file: &Taken,
) -> Result<(), StorageError> {
    let before = file.before.as_deref().map(digest);
    let after = file.content.as_deref().map(digest).unwrap_or_default();
    tx.execute(
        "INSERT INTO edits (operation_id, run_id, path, at, old, new, before_hash, after_hash,
             first, diff, added, removed, risk, written, state, draft_id)
         VALUES (?1, ?2, ?3, 0, '', '', ?4, ?5, 1, ?6, ?7, ?8, ?9,
             (SELECT max(rowid) FROM tool_operations), 'written', ?10)",
        params![
            operation.to_string(),
            run.to_string(),
            file.path,
            before,
            after,
            file.diff,
            file.added,
            file.removed,
            file.risk,
            draft
        ],
    )?;
    tx.execute(
        "INSERT INTO draft_files (draft_id, path, base, content, risk)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (draft_id, path) DO UPDATE SET content = excluded.content,
             risk = coalesce(draft_files.risk, excluded.risk)",
        params![draft, file.path, file.base, file.content, file.risk],
    )?;
    crossed(tx, draft, operation, &file.path, file.content.is_none())
}

fn crossed(
    tx: &Tx<'_>,
    draft: &str,
    operation: OperationId,
    path: &str,
    deleted: bool,
) -> Result<(), StorageError> {
    const WHO: &str = "SELECT e.run_id, a.name, r.parent_run IS NOT NULL, e.diff FROM edits e
         JOIN runs r ON r.id = e.run_id JOIN sessions s ON s.id = r.session_id
         JOIN agents a ON a.id = s.agent_id";
    type Wrote = (String, String, bool, String);
    fn wrote(row: &rusqlite::Row<'_>) -> rusqlite::Result<Wrote> {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
    }
    let (run, name, helping, diff): Wrote = tx.query_row(
        &format!("{WHO} WHERE e.operation_id = ?1 AND e.path = ?2"),
        params![operation.to_string(), path],
        wrote,
    )?;
    let earlier = tx
        .prepare_cached(&format!(
            "{WHO} WHERE e.draft_id = ?1 AND e.path = ?2 AND e.run_id != ?3 AND e.added > 0"
        ))?
        .query_map(params![draft, path, run], wrote)?
        .collect::<Result<Vec<_>, _>>()?;
    let marked = |diff: &str, mark: char| -> Vec<String> {
        diff.lines()
            .filter_map(|line| line.strip_prefix(mark))
            .map(|line| line.trim().to_owned())
            .filter(|line| line.len() >= 4 && line.chars().any(char::is_alphanumeric))
            .collect()
    };
    let removed = marked(&diff, '-');
    let said = earlier.iter().find_map(|(_, other, helper, wrote)| {
        if deleted {
            Some(format!("@{name} deletes a file @{other} changed"))
        } else {
            (helping && *helper && marked(wrote, '+').iter().any(|line| removed.contains(line)))
                .then(|| format!("@{name} replaced what @{other} wrote"))
        }
    });
    if let Some(said) = said {
        tx.execute(
            "UPDATE draft_files SET risk = coalesce(risk || '; ', '') || ?3
             WHERE draft_id = ?1 AND path = ?2 AND instr(coalesce(risk, ''), ?3) = 0",
            params![draft, path, said],
        )?;
    }
    Ok(())
}

fn runs_of(tx: &Tx<'_>, draft: &str) -> Result<Vec<String>, StorageError> {
    let mut statement = tx.prepare_cached("SELECT run_id FROM draft_runs WHERE draft_id = ?1")?;
    let found = statement
        .query_map([draft], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

fn drafted(tx: &Tx<'_>, draft: &str) -> Result<(), StorageError> {
    for run in runs_of(tx, draft)? {
        tx.event(protocol::EventKind::KeptChanged {
            run: parse_id(run)?,
        })?;
    }
    Ok(())
}

fn put_change(
    tx: &Tx<'_>,
    draft: &str,
    operation: OperationId,
    change: &Change,
    (disk, moved): (Option<Vec<u8>>, Option<Vec<u8>>),
) -> Result<Result<Overrides, String>, StorageError> {
    let held = |path: &str| -> Result<Option<Option<Vec<u8>>>, StorageError> {
        Ok(tx
            .query_row(
                "SELECT content FROM draft_files WHERE draft_id = ?1 AND path = ?2",
                params![draft, path],
                |row| row.get(0),
            )
            .optional()?)
    };
    let there = held(&change.path)?.unwrap_or_else(|| disk.clone());
    let writes = match &change.from {
        None => match change.onto(there.as_deref()) {
            Ok(content) => vec![(change.path.clone(), disk, content)],
            Err(why) => return Ok(Err(why)),
        },
        Some(from) => {
            if there.is_some() {
                return Ok(Err("a file with that name exists now".to_owned()));
            }
            let source = held(from)?.unwrap_or_else(|| moved.clone());
            match change.onto(source.as_deref()) {
                Ok(content) => vec![
                    (from.clone(), moved, None),
                    (change.path.clone(), disk, content),
                ],
                Err(why) => return Ok(Err(why)),
            }
        }
    };
    for (path, base, content) in &writes {
        tx.execute(
            "INSERT INTO draft_files (draft_id, path, base, content, risk)
             VALUES (?1, ?2, ?3, ?4, (SELECT risk FROM edits WHERE operation_id = ?5))
             ON CONFLICT (draft_id, path) DO UPDATE SET content = excluded.content,
                 risk = coalesce(draft_files.risk, excluded.risk)",
            params![draft, path, base, content, operation.to_string()],
        )?;
    }
    tx.execute(
        "UPDATE edits SET draft_id = ?2 WHERE operation_id = ?1",
        params![operation.to_string(), draft],
    )?;
    let deleted = change.from.is_none() && writes.iter().all(|(_, _, content)| content.is_none());
    crossed(tx, draft, operation, &change.path, deleted)?;
    Ok(Ok(writes
        .into_iter()
        .map(|(path, _, content)| (path, content))
        .collect()))
}
