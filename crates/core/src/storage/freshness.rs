use super::{
    Database, Execution, StorageError, Tx,
    execution::owned,
    finish::{finish, unfinished_children},
    is_terminal, parse_id,
    policy::permission_of,
};
use crate::tool::Tool;
use protocol::{Permission, RunId, state::RunState};
use rusqlite::{OptionalExtension, params};

pub const MAX_REDOS: u32 = 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Freshness {
    Fresh,
    Added(Vec<String>),
    Stale(&'static str),
}

pub(super) struct Change {
    pub memory: String,
    pub directive: Option<Directive>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Directive {
    Rule,
    Decision,
}

pub(super) fn log_position(tx: &Tx<'_>) -> Result<i64, StorageError> {
    Ok(tx.query_row(
        "SELECT coalesce(max(seq), 0) FROM memory_revisions",
        [],
        |row| row.get(0),
    )?)
}

pub(super) fn changes(
    tx: &Tx<'_>,
    workspace: &str,
    agent: &str,
    writer: Option<RunId>,
    since: i64,
) -> Result<Vec<Change>, StorageError> {
    let shared = permission_of(tx, agent, Tool::SharedMemory.name())? == Permission::Allow;
    let mut statement = tx.prepare_cached(
        "SELECT r.memory_id, r.revision, r.urgency, m.status, m.revision
         FROM memory_revisions r
         CROSS JOIN memories m ON m.id = r.memory_id
         LEFT JOIN memory_revisions p
             ON p.memory_id = r.memory_id AND p.revision = r.revision - 1
         WHERE r.seq > ?1 AND m.workspace_id = ?2
           AND (r.agent_id = ?3 OR p.agent_id = ?3
                OR (r.agent_id IS NULL OR p.seq IS NOT NULL AND p.agent_id IS NULL)
                   AND (?4 OR r.urgency = 'rule' OR p.urgency = 'rule'))
           AND NOT (r.revision = 1 AND (m.status = 'proposed' OR m.kind = 'experience'))
           AND NOT (r.revision = 1 AND r.author = 'agent' AND EXISTS (
               SELECT 1 FROM evidence e WHERE e.memory_id = r.memory_id AND e.run_id = ?5))",
    )?;
    let writer = writer.map(|run| run.to_string());
    let found = statement.query_map(params![since, workspace, agent, shared, writer], |row| {
        let (revision, urgency): (u32, String) = (row.get(1)?, row.get(2)?);
        let (status, head): (String, u32) = (row.get(3)?, row.get(4)?);
        let new = revision == 1 && head == 1 && status == "current";
        Ok(Change {
            memory: row.get(0)?,
            directive: match urgency.as_str() {
                "rule" if new => Some(Directive::Rule),
                "decision" if new => Some(Directive::Decision),
                _ => None,
            },
        })
    })?;
    Ok(found.collect::<Result<_, _>>()?)
}

struct Read {
    agent: String,
    workspace: String,
    since: Option<i64>,
}

fn read_of(tx: &Tx<'_>, run: RunId) -> Result<Read, StorageError> {
    Ok(tx.query_row(
        "SELECT a.id, a.workspace_id, r.read_seq FROM runs r
         JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
         WHERE r.id = ?1",
        [run.to_string()],
        |row| {
            Ok(Read {
                agent: row.get(0)?,
                workspace: row.get(1)?,
                since: row.get(2)?,
            })
        },
    )?)
}

pub(super) fn consumed(tx: &Tx<'_>, run: RunId) -> Result<Vec<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.id FROM runs c
         JOIN tool_operations o ON o.id = c.parent_operation
         JOIN session_messages m ON m.invocation_id = o.invocation_id AND m.superseded = 0
         WHERE c.parent_run = ?1 AND c.status = 'completed'",
    )?;
    let ids = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.into_iter().map(parse_id).collect()
}

fn upstream_holds(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    for child in consumed(tx, run)? {
        let read = read_of(tx, child)?;
        if let Some(since) = read.since
            && !changes(tx, &read.workspace, &read.agent, Some(child), since)?.is_empty()
        {
            return Ok(false);
        }
        if !upstream_holds(tx, child)? {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn assess(tx: &Tx<'_>, run: RunId) -> Result<Freshness, StorageError> {
    let read = read_of(tx, run)?;
    let Some(since) = read.since else {
        return Ok(Freshness::Fresh);
    };
    let changes = changes(tx, &read.workspace, &read.agent, Some(run), since)?;
    if changes.iter().any(|change| change.directive.is_none()) {
        return Ok(Freshness::Stale("something it remembers changed"));
    }
    if !upstream_holds(tx, run)? {
        return Ok(Freshness::Stale(
            "information behind another agent's answer changed",
        ));
    }
    if changes.is_empty() {
        return Ok(Freshness::Fresh);
    }
    Ok(Freshness::Added(
        changes
            .into_iter()
            .filter(|change| change.directive == Some(Directive::Decision))
            .map(|change| change.memory)
            .collect(),
    ))
}

pub(super) fn rewind(tx: &Tx<'_>, run: RunId, reason: &str) -> Result<bool, StorageError> {
    let id = run.to_string();
    let (generation, acted): (u32, bool) = tx.query_row(
        "SELECT r.generation, EXISTS (
             SELECT 1 FROM tool_operations o JOIN tasks t ON t.id = o.task_id
             WHERE t.run_id = r.id AND o.effect = 'external'
               AND o.status IN ('intent', 'succeeded', 'needs_resolution'))
         FROM runs r WHERE r.id = ?1",
        [&id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let refusal = if acted {
        Some(format!(
            "{reason} after an action that must not be repeated; check what happened before \
             asking again"
        ))
    } else if generation >= MAX_REDOS {
        Some(format!(
            "information this task used kept changing ({reason}); it started over {MAX_REDOS} \
             times, so ask again once things settle"
        ))
    } else {
        None
    };
    if let Some(refusal) = refusal {
        finish(tx, run, RunState::Failed, None, Some(&refusal))?;
        return Ok(false);
    }
    for child in unfinished_children(tx, run)? {
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM runs WHERE id = ?1",
                [child.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let ended = status
            .and_then(|status| RunState::parse(&status))
            .is_some_and(is_terminal);
        if !ended {
            finish(tx, child, RunState::Cancelled, None, None)?;
        }
    }
    tx.execute(
        "UPDATE tool_operations SET status = 'failed' WHERE status = 'intent'
         AND task_id = (SELECT id FROM tasks WHERE run_id = ?1)",
        [&id],
    )?;
    tx.execute(
        "UPDATE approvals SET status = 'cancelled' WHERE run_id = ?1 AND status = 'pending'",
        [&id],
    )?;
    tx.execute(
        "UPDATE session_messages SET superseded = 1 WHERE run_id = ?1
         AND seq > (SELECT min(seq) FROM session_messages WHERE run_id = ?1)",
        [&id],
    )?;
    tx.execute(
        "UPDATE runs SET generation = generation + 1, read_seq = NULL, attached = NULL,
             redo_reason = ?2 WHERE id = ?1",
        [&id, &reason.to_owned()],
    )?;
    Ok(true)
}

impl Database {
    pub fn start_over(&mut self, execution: &Execution, reason: &str) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            rewind(tx, execution.run, reason)?;
            Ok(())
        })
    }

    pub fn observations(
        &mut self,
        run: RunId,
    ) -> Result<Vec<(String, String, String)>, StorageError> {
        self.write(|tx| {
            let mut runs = vec![run];
            let mut found = Vec::new();
            while let Some(run) = runs.pop() {
                runs.extend(consumed(tx, run)?);
                let mut statement = tx.prepare_cached(
                    "SELECT o.tool, o.arguments_json, o.outcome_json FROM tool_operations o
                     JOIN tasks t ON t.id = o.task_id
                     JOIN session_messages m
                         ON m.invocation_id = o.invocation_id AND m.superseded = 0
                     WHERE t.run_id = ?1 AND o.status = 'succeeded'
                       AND o.tool IN ('list_files', 'read_file', 'search_files')",
                )?;
                let rows = statement.query_map([run.to_string()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                for row in rows {
                    let (tool, arguments, outcome) = row?;
                    found.push((tool, arguments, serde_json::from_str(&outcome)?));
                }
                for file in super::attach::attached(tx, run)? {
                    let arguments = file.arguments().to_string();
                    found.push(("read_file".to_owned(), arguments, file.content));
                }
            }
            Ok(found)
        })
    }
}
