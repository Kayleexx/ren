mod query;
mod reads;

pub(crate) use reads::GRAPH_SOURCE;
pub(super) use reads::{
    SearchRead, can_inspect, has_used_claims, history, holds, read, read_search, search_holds, used,
};

use super::{
    Database, StorageError, Tx,
    memory::{Note, invalid, private_scope, shared_scope},
    parse_id,
};
use crate::tool::evidence::{Observation, target};
use protocol::{Author, MemoryKind, MemoryStatus, Urgency};
use rusqlite::{OptionalExtension, params};
use std::sync::atomic::{AtomicI32, Ordering};

const MAX_ASSERTIONS: usize = 8;
const FORMAT: &str = "a connection is written like: graph: api=API | uses | db=Database. \
Before each = use lowercase letters, digits, - or _; after it a name of up to 80 characters; \
in the middle one of uses, depends_on, verifies_with, part_of, replaces, connects_to, primary_store";
const BATCH: i64 = 32;
const QUERY_TICKS: i32 = 250;

struct QueryBudget<'a>(&'a AtomicI32);

impl Drop for QueryBudget<'_> {
    fn drop(&mut self) {
        self.0.store(-1, Ordering::Relaxed);
    }
}

pub(super) fn bounded<T>(
    tx: &Tx<'_>,
    read: impl FnOnce() -> Result<T, StorageError>,
) -> Result<Option<T>, StorageError> {
    tx.graph_steps.store(QUERY_TICKS, Ordering::Relaxed);
    let budget = QueryBudget(tx.graph_steps);
    let result = read();
    let exhausted = budget.0.load(Ordering::Relaxed) == 0;
    drop(budget);
    match result {
        Ok(value) => Ok(Some(value)),
        Err(StorageError::Sqlite(error))
            if exhausted
                && error.sqlite_error_code() == Some(rusqlite::ErrorCode::OperationInterrupted) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Entity<'a> {
    key: &'a str,
    label: &'a str,
}

#[derive(Debug, PartialEq, Eq)]
struct Assertion<'a> {
    subject: Entity<'a>,
    predicate: &'a str,
    object: Entity<'a>,
    from: Option<i64>,
    until: Option<i64>,
}

fn key(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
        })
}

fn entity(text: &str) -> Option<Entity<'_>> {
    let (id, label) = text.split_once('=').unwrap_or((text, text));
    let (id, label) = (id.trim(), label.trim());
    (key(id)
        && !label.is_empty()
        && label.chars().count() <= 80
        && !label.chars().any(char::is_control))
    .then_some(Entity { key: id, label })
}

fn parse(line: &str) -> Option<Assertion<'_>> {
    let mut parts = line.strip_prefix("graph: ")?.split('|').map(str::trim);
    let subject = entity(parts.next()?)?;
    let predicate = parts.next()?;
    if !matches!(
        predicate,
        "uses"
            | "depends_on"
            | "verifies_with"
            | "part_of"
            | "replaces"
            | "connects_to"
            | "primary_store"
    ) {
        return None;
    }
    let object = entity(parts.next()?)?;
    let from = match parts.next() {
        None => None,
        Some(value) => Some(value.parse().ok()?),
    };
    let until = match parts.next() {
        None | Some("*") => None,
        Some(value) => Some(value.parse().ok()?),
    };
    if parts.next().is_some() || until.is_some_and(|end| from.is_none_or(|start| start >= end)) {
        return None;
    }
    Some(Assertion {
        subject,
        predicate,
        object,
        from,
        until,
    })
}

pub(super) fn plain(content: &str) -> String {
    if !content.contains("graph: ") {
        return content.to_owned();
    }
    content
        .lines()
        .filter(|line| !line.starts_with("graph-evidence: ") && parse(line).is_none())
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn record(
    tx: &Tx<'_>,
    seq: i64,
    note: &Note,
    observation: Option<&Observation>,
) -> Result<bool, StorageError> {
    if note.author != Author::User
        || note.kind != MemoryKind::Fact
        || note.urgency == Urgency::Rule
        || note.status != MemoryStatus::Current
        || !note.content.lines().any(|line| line.starts_with("graph: "))
    {
        if observation.is_some() {
            return Err(invalid(
                "only a current structured fact can have graph evidence",
            ));
        }
        return Ok(false);
    }
    if target(&note.content).map_err(invalid)?.is_some() != observation.is_some() {
        return Err(invalid(
            "the graph evidence was not captured for this version",
        ));
    }
    let scope = note
        .owner
        .as_deref()
        .map_or_else(|| shared_scope(&note.workspace), private_scope);
    let mut accepted = Vec::new();
    for line in note
        .content
        .lines()
        .filter(|line| line.starts_with("graph: "))
    {
        let mut assertion = parse(line).ok_or_else(|| invalid(FORMAT))?;
        if let Some(observation) = observation {
            if assertion.from.is_some() || assertion.until.is_some() {
                return Err(invalid(
                    "a captured file or Git source is a point observation; omit validity bounds",
                ));
            }
            assertion.from = Some(observation.at.0);
            assertion.until = Some(observation.at.0.saturating_add(1));
        }
        if !accepted.contains(&assertion) {
            accepted.push(assertion);
        }
    }
    if accepted.len() > MAX_ASSERTIONS {
        return Err(invalid(format!(
            "at most {MAX_ASSERTIONS} graph claims per note"
        )));
    }
    for (position, claim) in accepted.into_iter().enumerate() {
        tx.execute(
            "INSERT INTO knowledge_annotations VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                seq,
                position as i64,
                scope,
                claim.subject.key,
                claim.subject.label,
                claim.predicate,
                claim.object.key,
                claim.object.label,
                claim.subject.label.to_lowercase(),
                claim.object.label.to_lowercase(),
                claim.from,
                claim.until
            ],
        )?;
    }
    tx.execute(
        "INSERT INTO knowledge_pending VALUES (?1, ?2)",
        params![seq, scope],
    )?;
    if let Some(observation) = observation {
        tx.execute(
            "INSERT INTO knowledge_observations VALUES (?1, ?2, ?3, ?4)",
            params![
                seq,
                observation.locator,
                observation.digest,
                observation.at.0
            ],
        )?;
    }
    Ok(true)
}

pub(super) fn forget(tx: &Tx<'_>, memory: &str) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM knowledge_observations WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
        [memory],
    )?;
    tx.execute(
        "DELETE FROM knowledge_pending WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
        [memory],
    )?;
    tx.execute(
        "DELETE FROM knowledge_annotations WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
        [memory],
    )?;
    Ok(())
}

pub(super) fn changed_keys(
    tx: &Tx<'_>,
    memory: &str,
    revision: u32,
) -> Result<Vec<String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT a.scope, a.subject, a.object FROM knowledge_annotations a
         JOIN memory_revisions r ON r.seq = a.seq
         WHERE r.memory_id = ?1 AND r.revision IN (?2, ?2 - 1)",
    )?;
    let rows = statement.query_map(params![memory, revision], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut keys = std::collections::BTreeSet::new();
    for row in rows {
        let (scope, subject, object) = row?;
        keys.insert(format!("graph:{scope}:{subject}"));
        keys.insert(format!("graph:{scope}:{object}"));
    }
    Ok(keys.into_iter().collect())
}

fn project(tx: &Tx<'_>, seq: i64) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO knowledge_edges
         SELECT seq, position, scope, subject, object, subject_alias, object_alias
         FROM knowledge_annotations WHERE seq = ?1
         ON CONFLICT(seq, position) DO UPDATE SET scope = excluded.scope, subject = excluded.subject,
             object = excluded.object, subject_alias = excluded.subject_alias, object_alias = excluded.object_alias",
        [seq],
    )?;
    Ok(())
}

impl Database {
    pub fn connections_pending(&self) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM knowledge_pending UNION ALL SELECT 1 FROM knowledge_rebuild)",
            [], |row| row.get(0),
        )?)
    }

    pub fn rebuild_connections(&mut self) -> Result<(), StorageError> {
        self.write(|tx| {
            if tx.execute("INSERT OR IGNORE INTO knowledge_rebuild VALUES (1, 0)", [])? > 0 {
                tx.event(protocol::EventKind::ConnectionsRebuilding)?;
            }
            Ok(())
        })
    }

    pub fn project_connections(&mut self) -> Result<bool, StorageError> {
        self.write(|tx| {
            let pending = tx.prepare_cached("SELECT seq FROM knowledge_pending ORDER BY seq LIMIT ?1")?
                .query_map([BATCH], |row| row.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
            if !pending.is_empty() {
                for seq in pending {
                    project(tx, seq)?;
                    tx.execute("DELETE FROM knowledge_pending WHERE seq = ?1", [seq])?;
                    let memory = tx.query_row("SELECT memory_id FROM memory_revisions WHERE seq = ?1", [seq], |row| row.get(0))?;
                    tx.event(protocol::EventKind::MemoryChanged { memory: parse_id(memory)? })?;
                }
                return Ok(true);
            }
            let cursor = tx.query_row("SELECT seq FROM knowledge_rebuild WHERE id = 1", [], |row| row.get::<_, i64>(0)).optional()?;
            let Some(cursor) = cursor else {
                return Ok(false);
            };
            let batch = tx.prepare_cached(
                "SELECT DISTINCT seq FROM knowledge_annotations WHERE seq > ?1 ORDER BY seq LIMIT ?2",
            )?.query_map(params![cursor, BATCH], |row| row.get::<_, i64>(0))?.collect::<Result<Vec<_>, _>>()?;
            for &seq in &batch {
                project(tx, seq)?;
            }
            if let Some(last) = batch.last() {
                tx.execute("UPDATE knowledge_rebuild SET seq = ?1 WHERE id = 1", [last])?;
            } else {
                tx.execute("DELETE FROM knowledge_rebuild WHERE id = 1", [])?;
            }
            Ok(true)
        })
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "release benchmark for deterministic annotation extraction"]
    fn graph_annotation_extraction_cost() {
        use std::{hint::black_box, time::Instant};
        let text = "graph: gateway=Gateway | verifies_with | identity=Identity | 10 | 20";
        let count = 100_000;
        let start = Instant::now();
        for _ in 0..count {
            assert!(black_box(super::parse(black_box(text))).is_some());
        }
        let elapsed = start.elapsed();
        println!(
            "{count} structured annotations in {elapsed:?}, {:?} per annotation",
            elapsed / count
        );
    }
}
