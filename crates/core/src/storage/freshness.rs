use super::{
    Database, Execution, OwnEdit, StorageError, Tx, edits,
    execution::{owned, record_response},
    finish::{finish, unfinished_children},
    memory::demote_discarded,
    parse_id,
    policy::permission_of,
    recall::{held, recall_now, search_now},
    repair::{self, Plan},
};
use crate::{model::ModelResponse, tool::Tool};
use protocol::{InvocationId, OperationId, Permission, RunId, state::RunState};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_REDOS: u32 = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Repair {
    Restart,
    Scope,
    #[default]
    Selective,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Verdict {
    Fresh,
    Noted(Vec<String>),
    Added(Vec<String>),
    Redo(Redo),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Redo {
    pub reason: &'static str,
    pub boundary: Boundary,
    pub changed: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Boundary {
    Start,
    Operations(Vec<String>),
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct Reads {
    pub seq: i64,
    pub query: String,
    pub topic: Option<String>,
    pub found: Vec<String>,
    #[serde(default)]
    pub graph: Option<super::graph::SearchRead>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct Seen {
    pub ranked: Vec<String>,
    pub earlier: Vec<String>,
    #[serde(default)]
    pub reports: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Owner {
    Request,
    Operation(OperationId),
    Report(RunId),
}

#[derive(Clone, Debug)]
pub struct Observed {
    pub tool: String,
    pub arguments: String,
    pub before: String,
    pub at: i64,
    pub owner: Owner,
    pub edited: Vec<OwnEdit>,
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

const MAX_CHANGED: usize = 5;
pub(super) const FILE_TOOLS: [&str; 3] = ["list_files", "read_file", "search_files"];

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
    let everything = tx.repair() == Repair::Restart;
    let mut statement = tx.prepare_cached(
        "SELECT r.memory_id, r.revision, r.urgency, m.status, m.revision
         FROM memory_revisions r
         CROSS JOIN memories m ON m.id = r.memory_id
         LEFT JOIN memory_revisions p
             ON p.memory_id = r.memory_id AND p.revision = r.revision - 1
         WHERE r.seq > ?1 AND m.workspace_id = ?2
           AND (?6 OR r.agent_id = ?3 OR p.agent_id = ?3
                OR (r.agent_id IS NULL OR p.seq IS NOT NULL AND p.agent_id IS NULL)
                   AND (?4 OR r.urgency = 'rule' OR p.urgency = 'rule'))
           AND NOT (r.revision = 1 AND (m.status = 'proposed' OR m.kind = 'experience'))
           AND NOT (r.revision = 1 AND r.author = 'agent' AND EXISTS (
               SELECT 1 FROM evidence e WHERE e.memory_id = r.memory_id AND e.run_id = ?5))",
    )?;
    let writer = writer.map(|run| run.to_string());
    let found = statement.query_map(
        params![since, workspace, agent, shared, writer, everything],
        |row| {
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
        },
    )?;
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
         JOIN tool_operations o ON o.id = c.parent_operation AND o.superseded = 0
         JOIN session_messages m ON m.invocation_id = o.invocation_id AND m.superseded = 0
         WHERE c.parent_run = ?1 AND c.status = 'completed'",
    )?;
    let ids = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.into_iter().map(parse_id).collect()
}

fn written_by(tx: &Tx<'_>, run: RunId) -> Result<BTreeSet<String>, StorageError> {
    let mut statement =
        tx.prepare_cached("SELECT DISTINCT memory_id FROM evidence WHERE run_id = ?1")?;
    let found = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

fn context_holds(tx: &Tx<'_>, run: RunId, ignore: &BTreeSet<String>) -> Result<bool, StorageError> {
    Ok(entered(tx, run, ignore)?.is_some_and(|(new, displaced)| new.is_empty() && !displaced))
}

fn entered(
    tx: &Tx<'_>,
    run: RunId,
    ignore: &BTreeSet<String>,
) -> Result<Option<(Vec<String>, bool)>, StorageError> {
    let stored: Option<String> = tx.query_row(
        "SELECT recalled FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let Some(stored) = stored else {
        return Ok(None);
    };
    let seen: Seen = serde_json::from_str(&stored)?;
    let now = recall_now(tx, run)?;
    let current: BTreeSet<String> = now
        .rules
        .iter()
        .chain(&now.notes)
        .filter(|note| !note.experience && !ignore.contains(&note.id))
        .map(|note| note.version())
        .collect();
    let recorded: BTreeSet<String> = seen
        .ranked
        .into_iter()
        .filter(|version| {
            version
                .split_once('@')
                .is_none_or(|(id, _)| !ignore.contains(id))
        })
        .collect();
    let mut displaced = false;
    for version in recorded.difference(&current) {
        displaced = true;
        let id = version.split_once('@').map_or("", |(id, _)| id);
        if held(tx, run, id, "")?.is_none_or(|note| note.version() != *version) {
            return Ok(None);
        }
    }
    let mut new = Vec::new();
    for version in current.difference(&recorded) {
        match version.split_once('@') {
            Some((id, "1")) => new.push(id.to_owned()),
            _ => return Ok(None),
        }
    }
    for version in &seen.earlier {
        let Some((id, revision)) = version.split_once('@') else {
            return Ok(None);
        };
        let holds: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM memories
                 WHERE id = ?1 AND revision = ?2 AND status = 'current')",
            params![id, revision],
            |row| row.get(0),
        )?;
        if !holds {
            return Ok(None);
        }
    }
    Ok(Some((new, displaced)))
}

struct Live {
    id: String,
    tool: String,
    reads: Option<String>,
    turn: i64,
}

fn live_operations(tx: &Tx<'_>, run: RunId) -> Result<Vec<Live>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT o.id, o.tool, o.reads, m.seq
         FROM tool_operations o JOIN tasks t ON t.id = o.task_id
         JOIN session_messages m ON m.invocation_id = o.invocation_id
             AND m.superseded = 0 AND m.role = 'assistant'
         WHERE t.run_id = ?1 AND o.tool IN ('recall_memory', 'delegate')
           AND o.superseded = 0 AND o.status = 'succeeded'
         ORDER BY m.seq, o.rowid",
    )?;
    let found = statement
        .query_map([run.to_string()], |row| {
            Ok(Live {
                id: row.get(0)?,
                tool: row.get(1)?,
                reads: row.get(2)?,
                turn: row.get(3)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

fn unclassified_since(tx: &Tx<'_>, run: RunId, since: i64) -> Result<bool, StorageError> {
    let read = read_of(tx, run)?;
    let shared = permission_of(tx, &read.agent, Tool::SharedMemory.name())? == Permission::Allow;
    Ok(tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM memory_revisions r JOIN memories m ON m.id = r.memory_id
             WHERE r.seq > ?1 AND m.workspace_id = ?2 AND r.topics = ''
               AND (m.agent_id = ?3 OR (m.agent_id IS NULL AND ?4))
               AND NOT (r.revision = 1 AND (m.status = 'proposed' OR m.kind = 'experience'))
               AND NOT EXISTS (SELECT 1 FROM evidence e
                   WHERE e.memory_id = r.memory_id AND e.run_id = ?5))",
        params![since, read.workspace, read.agent, shared, run.to_string()],
        |row| row.get(0),
    )?)
}

fn search_holds(tx: &Tx<'_>, run: RunId, operation: &Live) -> Result<bool, StorageError> {
    let Some(reads) = operation.reads.as_deref() else {
        return Ok(false);
    };
    let reads: Reads = serde_json::from_str(reads)?;
    let found = search_now(tx, run, &reads.query, reads.topic.as_deref())?;
    if found != reads.found {
        return Ok(false);
    }
    if let Some(graph) = &reads.graph
        && !super::graph::search_holds(tx, run, graph)?
    {
        return Ok(false);
    }
    let restricted = reads.topic.as_deref().and_then(protocol::topic).is_some();
    Ok(!restricted || !unclassified_since(tx, run, reads.seq)?)
}

pub(super) fn graph_searches_hold(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    for operation in live_operations(tx, run)? {
        if operation.tool == "recall_memory"
            && let Some(reads) = &operation.reads
            && serde_json::from_str::<Reads>(reads)?.graph.is_some()
            && !search_holds(tx, run, &operation)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn helper_holds(tx: &Tx<'_>, operation: &str) -> Result<bool, StorageError> {
    let child: Option<String> = tx
        .query_row(
            "SELECT id FROM runs WHERE parent_operation = ?1 AND status = 'completed'",
            [operation],
            |row| row.get(0),
        )
        .optional()?;
    match child {
        Some(child) => completed_holds(tx, parse_id(child)?),
        None => Ok(true),
    }
}

fn named(found: &[Change]) -> Vec<String> {
    found
        .iter()
        .map(|change| format!("mem:{}", change.memory))
        .collect()
}

fn changed_since(tx: &Tx<'_>, run: RunId, since: i64) -> Result<Vec<String>, StorageError> {
    let read = read_of(tx, run)?;
    Ok(named(&changes(
        tx,
        &read.workspace,
        &read.agent,
        Some(run),
        since,
    )?))
}

fn helper_changed(tx: &Tx<'_>, operation: &str) -> Result<Vec<String>, StorageError> {
    let child: Option<String> = tx
        .query_row(
            "SELECT id FROM runs WHERE parent_operation = ?1 AND status = 'completed'",
            [operation],
            |row| row.get(0),
        )
        .optional()?;
    let Some(child) = child else {
        return Ok(Vec::new());
    };
    let child: RunId = parse_id(child)?;
    let mut found = match read_of(tx, child)?.since {
        Some(since) => changed_since(tx, child, since)?,
        None => Vec::new(),
    };
    for operation in live_operations(tx, child)? {
        if operation.tool == "delegate" {
            found.extend(helper_changed(tx, &operation.id)?);
        } else if let Some(reads) = &operation.reads {
            found.extend(changed_since(
                tx,
                child,
                serde_json::from_str::<Reads>(reads)?.seq,
            )?);
        }
    }
    Ok(found)
}

type StaleTurn = (Vec<String>, &'static str, Vec<String>);

fn undisturbed_helpers(tx: &Tx<'_>, run: RunId) -> Result<BTreeMap<String, RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.parent_operation, c.id FROM runs c JOIN tasks t ON t.run_id = c.id
         WHERE c.parent_run = ?1 AND c.status = 'completed'
           AND coalesce(c.read_seq, ?2) >= ?2
           AND NOT EXISTS (SELECT 1 FROM tool_operations o WHERE o.task_id = t.id
               AND o.tool IN ('recall_memory', 'delegate') AND o.superseded = 0
               AND o.status = 'succeeded')",
    )?;
    let rows = statement.query_map(params![run.to_string(), log_position(tx)?], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut found = BTreeMap::new();
    for row in rows {
        let (operation, child) = row?;
        found.insert(operation, parse_id(child)?);
    }
    Ok(found)
}

fn stale_operations(tx: &Tx<'_>, run: RunId) -> Result<Option<StaleTurn>, StorageError> {
    let mut earliest = None;
    let mut found = Vec::new();
    let mut changed = Vec::new();
    let mut reason = "something it remembers changed";
    let undisturbed = undisturbed_helpers(tx, run)?;
    for operation in live_operations(tx, run)? {
        if earliest.is_some_and(|turn| operation.turn > turn) {
            break;
        }
        let stale = match operation.tool.as_str() {
            "recall_memory" => !search_holds(tx, run, &operation)?,
            "delegate" => match undisturbed.get(&operation.id) {
                Some(child) => !super::graph::holds(tx, *child)?,
                None => !helper_holds(tx, &operation.id)?,
            },
            _ => false,
        };
        if stale {
            reason = match operation.tool.as_str() {
                "delegate" => "information behind another agent's answer changed",
                _ => "a search it ran would now find something different",
            };
            earliest = Some(operation.turn);
            changed.extend(match (operation.tool.as_str(), &operation.reads) {
                ("delegate", _) => helper_changed(tx, &operation.id)?,
                (_, Some(reads)) => {
                    changed_since(tx, run, serde_json::from_str::<Reads>(reads)?.seq)?
                }
                _ => Vec::new(),
            });
            found.push(operation.id);
        }
    }
    changed.sort();
    changed.dedup();
    changed.truncate(MAX_CHANGED);
    Ok(earliest.map(|_| (found, reason, changed)))
}

pub(super) fn completed_holds(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    if !super::graph::holds(tx, run)? {
        return Ok(false);
    }
    let read = read_of(tx, run)?;
    if let Some(since) = read.since {
        let changed = changes(tx, &read.workspace, &read.agent, Some(run), since)?;
        if !changed.is_empty() && !context_holds(tx, run, &written_by(tx, run)?)? {
            return Ok(false);
        }
    }
    Ok(stale_operations(tx, run)?.is_none())
}

fn upstream_holds(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    for child in consumed(tx, run)? {
        if !super::graph::holds(tx, child)? {
            return Ok(false);
        }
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

pub(super) fn age_reports(tx: &Tx<'_>, session: &str) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT p.id, c.id FROM runs p JOIN runs c ON c.parent_run = p.id
         WHERE p.session_id = ?1 AND p.asked = 1 AND p.outdated = 0
           AND p.status = 'completed' AND c.status = 'completed'",
    )?;
    let reports = statement
        .query_map([session], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (report, child) in reports {
        if !completed_holds(tx, parse_id(child)?)? {
            tx.execute("UPDATE runs SET outdated = 1 WHERE id = ?1", [report])?;
        }
    }
    Ok(())
}

pub(super) fn current_reports(tx: &Tx<'_>, session: &str) -> Result<Vec<String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT id FROM runs WHERE session_id = ?1 AND asked = 1 AND outdated = 0
           AND status = 'completed' ORDER BY rowid",
    )?;
    let reports = statement
        .query_map([session], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    Ok(reports)
}

fn used_reports(tx: &Tx<'_>, run: RunId) -> Result<Vec<String>, StorageError> {
    let stored: Option<String> = tx.query_row(
        "SELECT recalled FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    Ok(match stored {
        Some(stored) => serde_json::from_str::<Seen>(&stored)?.reports,
        None => Vec::new(),
    })
}

fn reports_hold(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let used = used_reports(tx, run)?;
    if used.is_empty() {
        return Ok(true);
    }
    let session: String = tx.query_row(
        "SELECT session_id FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    age_reports(tx, &session)?;
    let current = current_reports(tx, &session)?;
    Ok(used.iter().all(|report| current.contains(report)))
}

pub(super) fn assess(tx: &Tx<'_>, run: RunId) -> Result<Verdict, StorageError> {
    let read = read_of(tx, run)?;
    let Some(since) = read.since else {
        return Ok(Verdict::Fresh);
    };
    if !super::graph::holds(tx, run)? {
        return Ok(Verdict::Redo(Redo {
            reason: "a knowledge connection changed",
            boundary: Boundary::Start,
            changed: Vec::new(),
        }));
    }
    if !reports_hold(tx, run)? {
        return Ok(Verdict::Redo(Redo {
            reason: "information behind another agent's answer changed",
            boundary: Boundary::Start,
            changed: Vec::new(),
        }));
    }
    let found = changes(tx, &read.workspace, &read.agent, Some(run), since)?;
    let listed = |found: &[Change]| {
        let others: Vec<&Change> = found
            .iter()
            .filter(|change| change.directive.is_none())
            .take(MAX_CHANGED)
            .collect();
        others
            .into_iter()
            .map(|change| format!("mem:{}", change.memory))
            .collect::<Vec<_>>()
    };
    let mut noted = Vec::new();
    if tx.repair() != Repair::Selective {
        let reason = if found.iter().any(|change| change.directive.is_none()) {
            Some("something it remembers changed")
        } else if !upstream_holds(tx, run)? {
            Some("information behind another agent's answer changed")
        } else {
            None
        };
        if let Some(reason) = reason {
            return Ok(Verdict::Redo(Redo {
                reason,
                boundary: Boundary::Start,
                changed: listed(&found),
            }));
        }
    } else {
        if found.iter().any(|change| change.directive.is_none()) {
            let mut ignore = written_by(tx, run)?;
            ignore.extend(
                found
                    .iter()
                    .filter(|change| change.directive.is_some())
                    .map(|change| change.memory.clone()),
            );
            let holds = if super::objective::coordinator(tx, run)? {
                entered(tx, run, &ignore)?
                    .map(|(new, _)| noted = new)
                    .is_some()
            } else {
                context_holds(tx, run, &ignore)?
            };
            if !holds {
                return Ok(Verdict::Redo(Redo {
                    reason: "something it remembers changed",
                    boundary: Boundary::Start,
                    changed: listed(&found),
                }));
            }
        }
        if let Some((operations, reason, changed)) = stale_operations(tx, run)? {
            return Ok(Verdict::Redo(Redo {
                reason,
                boundary: Boundary::Operations(operations),
                changed,
            }));
        }
    }
    if !found.iter().any(|change| change.directive.is_some()) {
        return Ok(if noted.is_empty() {
            Verdict::Fresh
        } else {
            Verdict::Noted(noted)
        });
    }
    noted.extend(
        found
            .into_iter()
            .filter(|change| change.directive == Some(Directive::Decision))
            .map(|change| change.memory),
    );
    Ok(Verdict::Added(noted))
}

fn turn_of(tx: &Tx<'_>, operation: &str) -> Result<Option<i64>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT m.seq FROM tool_operations o JOIN session_messages m
                 ON m.invocation_id = o.invocation_id AND m.superseded = 0
                 AND m.role = 'assistant'
             WHERE o.id = ?1 AND o.superseded = 0",
            [operation],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn rewind(
    tx: &Tx<'_>,
    run: RunId,
    redo: &Redo,
    discarded: Option<InvocationId>,
) -> Result<bool, StorageError> {
    let id = run.to_string();
    let generation: u32 =
        tx.query_row("SELECT generation FROM runs WHERE id = ?1", [&id], |row| {
            row.get(0)
        })?;
    let coordinator = super::objective::coordinator(tx, run)?;
    if coordinator
        && tx.repair() == Repair::Selective
        && let Boundary::Operations(operations) = &redo.boundary
    {
        repair::set_aside(tx, run, redo, operations, discarded, generation + 1)?;
        return Ok(true);
    }
    let mut redone = Vec::new();
    let mut turn = None;
    if let Boundary::Operations(operations) = &redo.boundary {
        for operation in operations {
            if let Some(seq) = turn_of(tx, operation)? {
                if turn.is_none_or(|earliest| seq < earliest) {
                    turn = Some(seq);
                    redone.clear();
                }
                if turn == Some(seq) {
                    redone.push(operation.clone());
                }
            }
        }
    }
    let acted: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM tool_operations o JOIN tasks t ON t.id = o.task_id
             LEFT JOIN session_messages m ON m.invocation_id = o.invocation_id
                 AND m.role = 'assistant' AND m.superseded = 0
             WHERE t.run_id = ?1 AND o.effect = 'external' AND o.superseded = 0
               AND o.status IN ('intent', 'succeeded', 'needs_resolution')
               AND (?2 IS NULL OR m.seq > ?2 OR o.id IN (SELECT value FROM json_each(?3))))",
        params![id, turn, serde_json::to_string(&redone)?],
        |row| row.get(0),
    )?;
    let reason = redo.reason;
    let refusal = if acted {
        Some(format!(
            "{reason} after an action that must not be repeated; check what happened before \
             asking again"
        ))
    } else if generation % (MAX_REDOS + 1) == MAX_REDOS {
        Some(format!(
            "information this task used kept changing ({reason}); it started over {MAX_REDOS} \
             times, so ask again once things settle"
        ))
    } else {
        None
    };
    if let Some(refusal) = refusal {
        if coordinator && !acted {
            super::budget::stop(tx, run, "stalled")?;
            tx.execute(
                "UPDATE objectives SET stop_detail = ?2 WHERE run_id = ?1 AND stop = 'stalled'",
                [&id, &refusal],
            )?;
            tx.execute(
                "UPDATE runs SET generation = generation + 1 WHERE id = ?1",
                [&id],
            )?;
            return Ok(false);
        }
        demote_discarded(tx, run, false)?;
        finish(tx, run, RunState::Failed, None, Some(&refusal))?;
        return Ok(false);
    }
    let plan = Plan::of(tx, run, turn, &redone, discarded)?;
    repair::record(tx, run, redo, &plan, generation + 1)?;
    tx.execute(
        "UPDATE tool_operations SET status = 'failed', superseded = 1 WHERE status = 'intent'
         AND task_id = (SELECT id FROM tasks WHERE run_id = ?1)",
        [&id],
    )?;
    tx.execute(
        "UPDATE approvals SET status = 'cancelled' WHERE run_id = ?1 AND status = 'pending'",
        [&id],
    )?;
    match turn {
        None => {
            tx.execute(
                "UPDATE session_messages SET superseded = 1 WHERE run_id = ?1
                 AND seq > (SELECT min(seq) FROM session_messages WHERE run_id = ?1)",
                [&id],
            )?;
        }
        Some(turn) => {
            tx.execute(
                "UPDATE session_messages SET superseded = 1 WHERE run_id = ?1 AND seq > ?2
                 AND NOT (role = 'tool' AND seq < coalesce((
                     SELECT min(seq) FROM session_messages
                     WHERE run_id = ?1 AND role = 'assistant' AND superseded = 0 AND seq > ?2),
                     9223372036854775807)
                   AND tool_call_id IN (
                     SELECT json_extract(c.value, '$.id')
                     FROM session_messages a, json_each(a.tool_calls_json) c
                     WHERE a.run_id = ?1 AND a.seq = ?2
                       AND json_extract(c.value, '$.id') NOT IN (
                           SELECT o.call_id FROM tool_operations o
                           WHERE o.id IN (SELECT value FROM json_each(?3)))))",
                params![id, turn, serde_json::to_string(&redone)?],
            )?;
            tx.execute(
                "UPDATE tool_operations SET superseded = 1
                 WHERE id IN (SELECT value FROM json_each(?1))",
                [serde_json::to_string(&redone)?],
            )?;
        }
    }
    tx.execute(
        "UPDATE tool_operations SET superseded = 1
         WHERE superseded = 0 AND task_id = (SELECT id FROM tasks WHERE run_id = ?1)
           AND invocation_id IN (SELECT invocation_id FROM session_messages
               WHERE run_id = ?1 AND superseded = 1 AND role = 'assistant'
                 AND invocation_id IS NOT NULL)",
        [&id],
    )?;
    demote_discarded(tx, run, true)?;
    for child in unfinished_children(tx, run)? {
        let kept: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
                 WHERE c.id = ?1 AND o.superseded = 0)",
            [child.to_string()],
            |row| row.get(0),
        )?;
        if !kept && !super::is_terminal(super::execution::run_status(tx, child)?) {
            finish(tx, child, RunState::Cancelled, None, None)?;
        }
    }
    if turn.is_none() {
        tx.execute("DELETE FROM knowledge_reads WHERE run_id = ?1", [&id])?;
        tx.execute("DELETE FROM knowledge_history WHERE run_id = ?1", [&id])?;
        tx.execute(
            "UPDATE runs SET read_seq = NULL, attached = NULL, recalled = NULL WHERE id = ?1",
            [&id],
        )?;
    }
    tx.execute(
        "UPDATE runs SET generation = generation + 1, redo_reason = ?2 WHERE id = ?1",
        [&id, &reason.to_owned()],
    )?;
    Ok(true)
}

impl Database {
    pub fn start_over(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
        stale: &[Owner],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            record_response(tx, invocation, response)?;
            let operations: Vec<String> = stale
                .iter()
                .filter_map(|owner| match owner {
                    Owner::Operation(id) => Some(id.to_string()),
                    Owner::Request | Owner::Report(_) => None,
                })
                .collect();
            let mut reported = false;
            for owner in stale {
                if let Owner::Report(report) = owner {
                    tx.execute(
                        "UPDATE runs SET outdated = 1 WHERE id = ?1",
                        [report.to_string()],
                    )?;
                    reported = true;
                }
            }
            let from_start = tx.repair() != Repair::Selective
                || reported
                || stale.contains(&Owner::Request)
                || operations.is_empty();
            let boundary = if from_start {
                Boundary::Start
            } else {
                Boundary::Operations(operations)
            };
            let redo = Redo {
                reason: "a file it read has changed",
                boundary,
                changed: vec!["file".to_owned()],
            };
            rewind(tx, execution.run, &redo, Some(invocation))?;
            Ok(())
        })
    }

    pub fn observations(&mut self, run: RunId) -> Result<Vec<Observed>, StorageError> {
        self.write(|tx| {
            let mut found = Vec::new();
            collect(tx, run, None, &mut found)?;
            for report in used_reports(tx, run)? {
                let child: Option<String> = tx
                    .query_row(
                        "SELECT id FROM runs WHERE parent_run = ?1 AND status = 'completed'",
                        [&report],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(child) = child else {
                    continue;
                };
                let report: RunId = parse_id(report)?;
                let mut read = Vec::new();
                collect(tx, parse_id(child)?, None, &mut read)?;
                found.extend(read.into_iter().map(|observed| Observed {
                    owner: Owner::Report(report),
                    ..observed
                }));
            }
            edited_by(tx, &[run], &mut found)?;
            Ok(found)
        })
    }
}

pub(super) fn observed(tx: &Tx<'_>, run: RunId) -> Result<Vec<Observed>, StorageError> {
    let mut found = Vec::new();
    collect(tx, run, None, &mut found)?;
    edited_by(tx, &[run], &mut found)?;
    Ok(found)
}

pub(super) fn edited_by(
    tx: &Tx<'_>,
    runs: &[RunId],
    found: &mut [Observed],
) -> Result<(), StorageError> {
    let mut own = Vec::new();
    for run in runs {
        own.extend(edits::own(tx, *run)?);
    }
    if !own.is_empty() {
        for observed in found {
            observed.edited = edits::later(&own, observed.at);
        }
    }
    Ok(())
}

fn collect(
    tx: &Tx<'_>,
    run: RunId,
    under: Option<&OperationId>,
    found: &mut Vec<Observed>,
) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT o.id, o.tool, o.arguments_json, o.outcome_json, o.rowid FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         JOIN session_messages m ON m.invocation_id = o.invocation_id AND m.superseded = 0
         WHERE t.run_id = ?1 AND o.superseded = 0 AND o.status = 'succeeded'
         GROUP BY o.id ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([run.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, tool, arguments, outcome, at) in rows {
        let operation: OperationId = parse_id(id.clone())?;
        let owner = Owner::Operation(under.copied().unwrap_or(operation));
        if FILE_TOOLS.contains(&tool.as_str()) {
            found.push(Observed {
                tool,
                arguments,
                before: serde_json::from_str(&outcome)?,
                at,
                owner,
                edited: Vec::new(),
            });
        } else if tool == Tool::Delegate.name() {
            let child: Option<String> = tx
                .query_row(
                    "SELECT id FROM runs WHERE parent_operation = ?1 AND status = 'completed'",
                    [&id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(child) = child {
                collect(
                    tx,
                    parse_id(child)?,
                    Some(&under.copied().unwrap_or(operation)),
                    found,
                )?;
            }
        }
    }
    for file in super::attach::attached(tx, run)? {
        if let Some(child) = file.report() {
            collect(tx, child, under, found)?;
        }
        if let Some((tool, arguments)) = file.observed() {
            found.push(Observed {
                tool,
                arguments,
                before: file.content,
                at: 0,
                owner: under.copied().map_or(Owner::Request, Owner::Operation),
                edited: Vec::new(),
            });
        }
    }
    Ok(())
}
