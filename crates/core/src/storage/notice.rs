//! Scoped notices: which unfinished runs relied on something that has since changed.
//!
//! A run records the revision of each input it used, under a key naming that input. A writer
//! advances the key in its own transaction and learns exactly which runs to wake. The stored
//! revisions are the truth, so a notice that is lost is found again by comparing them.

use super::{StorageError, Tx, parse_id};
use protocol::RunId;
use rusqlite::params;

/// Records that the run now relies on `key`. The first revision it saw is kept.
pub(super) fn depend(tx: &Tx<'_>, run: RunId, key: &str) -> Result<(), StorageError> {
    // A key without a revision row could not be compared later.
    tx.execute("INSERT OR IGNORE INTO revisions VALUES (?1, 0)", [key])?;
    tx.execute(
        "INSERT OR IGNORE INTO run_dependencies
         SELECT ?1, key, revision FROM revisions WHERE key = ?2",
        params![run.to_string(), key],
    )?;
    Ok(())
}

/// Moves `key` on and names the unfinished runs that relied on it.
pub(super) fn advance(tx: &Tx<'_>, key: &str) -> Result<Vec<RunId>, StorageError> {
    tx.execute(
        "INSERT INTO revisions VALUES (?1, 1)
         ON CONFLICT (key) DO UPDATE SET revision = revision + 1",
        [key],
    )?;
    let mut statement = tx.prepare_cached(
        "SELECT r.id FROM run_dependencies d JOIN runs r ON r.id = d.run_id
         WHERE d.key = ?1 AND r.status IN ('queued', 'running', 'waiting')",
    )?;
    let runs = statement
        .query_map([key], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    runs.into_iter().map(parse_id).collect()
}

/// The inputs that moved since the run used them, with their current revisions.
pub(super) fn changed(tx: &Tx<'_>, run: RunId) -> Result<Vec<(String, i64)>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT d.key, v.revision FROM run_dependencies d JOIN revisions v ON v.key = d.key
         WHERE d.run_id = ?1 AND v.revision != d.revision",
    )?;
    let changed = statement
        .query_map([run.to_string()], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(changed)
}

/// Records that the change was examined and does not affect the run.
pub(super) fn accept(
    tx: &Tx<'_>,
    run: RunId,
    key: &str,
    revision: i64,
) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE run_dependencies SET revision = ?3 WHERE run_id = ?1 AND key = ?2",
        params![run.to_string(), key, revision],
    )?;
    Ok(())
}
