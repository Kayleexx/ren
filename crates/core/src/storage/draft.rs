use super::{
    Database, Execution, RunConfig, StorageError, Tx,
    decisions::{self, Proof},
    edits,
    execution::{owned, settle_tool},
    parse_id,
    policy::permission_of,
    seen,
};
use crate::draft::QUOTA;
use crate::tool::{CHANGED, Change, Overrides, Taken, Tool, digest};
use protocol::{DraftState, OperationId, Permission, RunId, WorkspaceId};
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
    pub mode: Option<u32>,
    pub left: Vec<(String, Option<Vec<u8>>)>,
}

pub(crate) struct Finished<'a> {
    pub call_id: &'a str,
    pub succeeded: bool,
    pub output: &'a str,
    pub files: &'a [Taken],
    pub clashed: &'a [Taken],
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
    pub mode: Option<u32>,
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

pub(super) fn read(connection: &Connection, id: &str) -> Result<Draft, StorageError> {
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

pub(super) fn open_of(connection: &Connection, run: RunId) -> Result<Option<String>, StorageError> {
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
                     AND e.moved_from IS NOT NULL ORDER BY e.rowid DESC LIMIT 1), mode
             FROM draft_files f WHERE draft_id = ?1 ORDER BY path",
        )?;
        let mut found = statement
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
                    mode: row.get(8)?,
                    left: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut statement = self.connection.prepare_cached(
            "SELECT c.path, a.name, c.content FROM clashes c JOIN runs r ON r.id = c.run_id
                 JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
             WHERE c.draft_id = ?1 ORDER BY c.rowid",
        )?;
        let mut rows = statement.query([draft])?;
        while let Some(row) = rows.next()? {
            let path: String = row.get(0)?;
            if let Some(file) = found.iter_mut().find(|file| file.path == path) {
                file.left.push((row.get(1)?, row.get(2)?));
            }
        }
        Ok(found)
    }

    pub fn draft_layer(&self, run: RunId) -> Result<Overrides, StorageError> {
        let Some(draft) = open_of(&self.connection, run)? else {
            return Ok(Vec::new());
        };
        seen::view(&self.connection, &draft, run)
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
            let outcome = put_change(
                tx,
                (&draft, execution.run),
                operation,
                &change,
                (disk, moved),
            )?;
            if outcome.is_ok() {
                shown(tx, execution.run, &draft)?;
                stamp(tx, &draft)?;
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
            clashed,
            proof,
        } = finished;
        self.write(|tx| {
            owned(tx, execution)?;
            if let Some(proof) = &proof {
                decisions::prove(tx, execution.run, operation, proof)?;
            }
            let mut said = output.to_owned();
            let mut kept = Vec::new();
            if !files.is_empty() || !clashed.is_empty() {
                let draft = opened(tx, execution, operation)?;
                for file in clashed {
                    let (mine, now) = (file.content.as_deref(), file.before.as_deref());
                    seen::clashed(tx, &draft, execution.run, &file.path, mine, now)?;
                    said.push_str(&format!(
                        "\n[not kept: {} was saved during this task; the saved file is left \
                         alone and this change is listed in the review; read it first]",
                        file.path
                    ));
                }
                let own = seen::keeps_own(tx, execution.run)?;
                let mut used = tx.query_row(
                    "SELECT coalesce(sum(coalesce(length(base), 0) + coalesce(length(content), 0)),
                         0) FROM draft_files WHERE draft_id = ?1",
                    [&draft],
                    |row| row.get::<_, i64>(0),
                )?
                .unsigned_abs();
                for file in files {
                    let size = |side: &Option<Vec<u8>>| side.as_ref().map_or(0, Vec::len) as u64;
                    let had = tx
                        .query_row(
                            "SELECT coalesce(length(base), 0) + coalesce(length(content), 0)
                                 FROM draft_files WHERE draft_id = ?1 AND path = ?2",
                            params![draft, file.path],
                            |row| row.get::<_, i64>(0),
                        )
                        .optional()?
                        .unwrap_or_default()
                        .unsigned_abs();
                    let after = used.saturating_sub(had) + size(&file.base) + size(&file.content);
                    if after > QUOTA {
                        said.push_str(&format!(
                            "\n[not kept: {} does not fit; a task's unapplied changes may take \
                             500 MiB, so apply or discard these first]",
                            file.path
                        ));
                        continue;
                    }
                    let now =
                        in_draft(tx, &draft, &file.path)?.unwrap_or_else(|| file.base.clone());
                    let (before, mine) = (file.before.as_deref(), file.content.as_deref());
                    let Some(both) = seen::merge(before, mine, now.as_deref()) else {
                        seen::clashed(tx, &draft, execution.run, &file.path, mine, now.as_deref())?;
                        said.push_str(&format!(
                            "\n[not kept: {} was changed by another agent meanwhile; \
                             read it and run again]",
                            file.path
                        ));
                        continue;
                    };
                    let merged = Taken {
                        before: now,
                        content: both,
                        ..file.clone()
                    };
                    put_file(tx, &draft, execution.run, operation, &merged)?;
                    used = after;
                    seen::wrote(tx, &draft, execution.run, &file.path, before, mine)?;
                    let shown = if own { &file.content } else { &merged.content };
                    kept.push((merged.path.clone(), shown.clone()));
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
                stamp(tx, &draft)?;
            }
            settle_tool(tx, execution, operation, call_id, succeeded, &said)?;
            Ok(kept)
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

    pub fn finish_journal(&mut self, draft: &str, told: Option<&str>) -> Result<(), StorageError> {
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
                "UPDATE drafts SET state = ?2, interrupted = ?3 WHERE id = ?1",
                params![draft, to, told],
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

    pub(super) fn reviews(&self, workspace: WorkspaceId) -> Result<Vec<RunId>, StorageError> {
        self.drafted_runs(
            workspace,
            "d.state = 'open' AND NOT EXISTS (SELECT 1 FROM runs b
                 WHERE b.session_id = d.session_id
                     AND b.status IN ('queued', 'running', 'waiting'))",
        )
    }

    pub(super) fn interrupted(&self, workspace: WorkspaceId) -> Result<Vec<RunId>, StorageError> {
        self.drafted_runs(workspace, "d.interrupted IS NOT NULL")
    }

    pub fn take_interrupted(&mut self, draft: &str) -> Result<Option<String>, StorageError> {
        let told: Option<String> = self.connection.query_row(
            "SELECT interrupted FROM drafts WHERE id = ?1",
            [draft],
            |row| row.get(0),
        )?;
        if told.is_some() {
            self.write(|tx| {
                tx.execute(
                    "UPDATE drafts SET interrupted = NULL WHERE id = ?1",
                    [draft],
                )?;
                drafted(tx, draft)
            })?;
        }
        Ok(told)
    }

    fn drafted_runs(
        &self,
        workspace: WorkspaceId,
        wanted: &str,
    ) -> Result<Vec<RunId>, StorageError> {
        let mut statement = self.connection.prepare_cached(&format!(
            "SELECT (SELECT r.run_id FROM draft_runs r WHERE r.draft_id = d.id
                     ORDER BY r.rowid DESC LIMIT 1)
             FROM drafts d JOIN sessions s ON s.id = d.session_id JOIN agents a ON a.id = s.agent_id
             WHERE a.workspace_id = ?1 AND {wanted}",
        ))?;
        let rows = statement
            .query_map([workspace.to_string()], |row| {
                row.get::<_, Option<String>>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter().flatten().map(parse_id).collect()
    }
}

pub(super) fn shown(tx: &Tx<'_>, run: RunId, draft: &str) -> Result<(), StorageError> {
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

fn stamp(tx: &Tx<'_>, draft: &str) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT path, digest, CASE WHEN digest IS NULL THEN content END
         FROM draft_files WHERE draft_id = ?1 AND (base IS NOT NULL OR content IS NOT NULL)",
    )?;
    let files = statement
        .query_map([draft], |row| {
            let content: Option<Vec<u8>> = row.get(2)?;
            let held: Option<String> = row.get(1)?;
            Ok((row.get(0)?, held.or_else(|| content.as_deref().map(digest))))
        })?
        .collect::<Result<Vec<(String, Option<String>)>, _>>()?;
    tx.execute(
        "UPDATE drafts SET hash = ?2 WHERE id = ?1",
        params![draft, crate::receipt::combined(files)],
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

fn in_draft(tx: &Tx<'_>, draft: &str, path: &str) -> Result<Option<Option<Vec<u8>>>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT content FROM draft_files WHERE draft_id = ?1 AND path = ?2
                 AND (base IS NOT NULL OR content IS NOT NULL)",
            params![draft, path],
            |row| row.get(0),
        )
        .optional()?)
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
        "INSERT INTO draft_files (draft_id, path, base, content, risk, digest)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (draft_id, path) DO UPDATE SET content = excluded.content,
             base = iif(draft_files.base IS NULL AND draft_files.content IS NULL,
                 excluded.base, draft_files.base),
             digest = excluded.digest, risk = coalesce(draft_files.risk, excluded.risk)",
        params![
            draft,
            file.path,
            file.base,
            file.content,
            file.risk,
            file.content.as_deref().map(digest)
        ],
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

struct Written {
    path: String,
    base: Option<Vec<u8>>,
    before: Option<Vec<u8>>,
    mine: Option<Vec<u8>>,
    now: Option<Vec<u8>>,
}

fn put_change(
    tx: &Tx<'_>,
    (draft, run): (&str, RunId),
    operation: OperationId,
    change: &Change,
    (disk, moved): (Option<Vec<u8>>, Option<Vec<u8>>),
) -> Result<Result<Overrides, String>, StorageError> {
    let both = |path: &str, on_disk: &Option<Vec<u8>>| -> Result<_, StorageError> {
        let now = in_draft(tx, draft, path)?.unwrap_or_else(|| on_disk.clone());
        let before = seen::held(tx, draft, run, path)?.unwrap_or_else(|| on_disk.clone());
        Ok((before, now))
    };
    let (before, now) = both(&change.path, &disk)?;
    let writes = match &change.from {
        None => match change.onto(before.as_deref()) {
            Ok(mine) => vec![Written {
                path: change.path.clone(),
                base: disk,
                before,
                mine,
                now,
            }],
            Err(why) => return Ok(Err(why)),
        },
        Some(from) => {
            if before.is_some() {
                return Ok(Err("a file with that name exists now".to_owned()));
            }
            let (source, source_now) = both(from, &moved)?;
            match change.onto(source.as_deref()) {
                Ok(mine) => vec![
                    Written {
                        path: from.clone(),
                        base: moved,
                        before: source,
                        mine: None,
                        now: source_now,
                    },
                    Written {
                        path: change.path.clone(),
                        base: disk,
                        before,
                        mine,
                        now,
                    },
                ],
                Err(why) => return Ok(Err(why)),
            }
        }
    };
    let merged: Option<Vec<_>> = writes
        .iter()
        .map(|w| seen::merge(w.before.as_deref(), w.mine.as_deref(), w.now.as_deref()))
        .collect();
    let Some(merged) = merged else {
        for w in &writes {
            seen::clashed(tx, draft, run, &w.path, w.mine.as_deref(), w.now.as_deref())?;
        }
        return Ok(Err(CHANGED.to_owned()));
    };
    for (w, content) in writes.iter().zip(&merged) {
        tx.execute(
            "INSERT INTO draft_files (draft_id, path, base, content, risk, digest)
             VALUES (?1, ?2, ?3, ?4, (SELECT risk FROM edits WHERE operation_id = ?5), ?6)
             ON CONFLICT (draft_id, path) DO UPDATE SET content = excluded.content,
             base = iif(draft_files.base IS NULL AND draft_files.content IS NULL,
                 excluded.base, draft_files.base),
                 digest = excluded.digest,
                 risk = coalesce(draft_files.risk, excluded.risk)",
            params![
                draft,
                w.path,
                w.base,
                content,
                operation.to_string(),
                content.as_deref().map(digest)
            ],
        )?;
        let (before, mine) = (w.before.as_deref(), w.mine.as_deref());
        seen::wrote(tx, draft, run, &w.path, before, mine)?;
    }
    tx.execute(
        "UPDATE edits SET draft_id = ?2 WHERE operation_id = ?1",
        params![operation.to_string(), draft],
    )?;
    let deleted = change.from.is_none() && merged.iter().all(Option::is_none);
    crossed(tx, draft, operation, &change.path, deleted)?;
    let own = seen::keeps_own(tx, run)?;
    Ok(Ok(writes
        .into_iter()
        .zip(merged)
        .map(|(w, both)| (w.path, if own { w.mine } else { both }))
        .collect()))
}
