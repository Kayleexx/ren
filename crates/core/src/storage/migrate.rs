//! Forward-only migrations tracked in `user_version`. Released files are never edited.

use super::StorageError;
use rusqlite::{Connection, TransactionBehavior};

const APPLICATION_ID: i64 = 0x5245_4E31; // "REN1"
pub(super) const MIGRATIONS: &[&str] = &[
    include_str!("migrations/0001_foundation.sql"),
    include_str!("migrations/0002_agents.sql"),
    include_str!("migrations/0003_indexes.sql"),
    include_str!("migrations/0004_scheduling.sql"),
    include_str!("migrations/0005_avatars.sql"),
    include_str!("migrations/0006_memory.sql"),
    include_str!("migrations/0007_context.sql"),
    include_str!("migrations/0008_sessions.sql"),
    include_str!("migrations/0009_repair.sql"),
    include_str!("migrations/0010_reports.sql"),
    include_str!("migrations/0011_knowledge.sql"),
    include_str!("migrations/0012_history_indexes.sql"),
    include_str!("migrations/0013_objectives.sql"),
    include_str!("migrations/0014_goal_history.sql"),
    include_str!("migrations/0015_hurried.sql"),
    include_str!("migrations/0016_current_messages.sql"),
    include_str!("migrations/0017_kept.sql"),
    include_str!("migrations/0018_memory.sql"),
    include_str!("migrations/0019_web.sql"),
    include_str!("migrations/0020_auto.sql"),
    include_str!("migrations/0021_grows.sql"),
    include_str!("migrations/0022_exact.sql"),
    include_str!("migrations/0023_edits.sql"),
    include_str!("migrations/0024_delete.sql"),
    include_str!("migrations/0025_unfinished_replies.sql"),
    include_str!("migrations/0026_refused_changes.sql"),
    include_str!("migrations/0027_test_check.sql"),
    include_str!("migrations/0028_drafts.sql"),
    include_str!("migrations/0029_receipt.sql"),
    include_str!("migrations/0030_honest.sql"),
    include_str!("migrations/0031_outside.sql"),
    include_str!("migrations/0032_listed.sql"),
    include_str!("migrations/0033_resumed.sql"),
    include_str!("migrations/0034_modes.sql"),
    include_str!("migrations/0035_interrupted.sql"),
];
pub const SCHEMA_VERSION: u32 = MIGRATIONS.len() as u32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Migration {
    Initialized { to: u32 },
    Upgraded { from: u32, to: u32 },
    Current { version: u32 },
}

/// The schema version of a Ren (or empty) database this build can use.
pub(super) fn version(connection: &Connection) -> Result<u32, StorageError> {
    version_within(connection, SCHEMA_VERSION)
}

fn version_within(connection: &Connection, supported: u32) -> Result<u32, StorageError> {
    let pragma = |name| connection.pragma_query_value(None, name, |row| row.get::<_, i64>(0));
    let application = pragma("application_id")?;
    let version = pragma("user_version")?;
    if application != APPLICATION_ID {
        let objects: i64 =
            connection.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get(0))?;
        if application != 0 || version != 0 || objects != 0 {
            return Err(StorageError::Foreign);
        }
    }
    u32::try_from(version)
        .ok()
        .filter(|version| *version <= supported)
        .ok_or(StorageError::TooNew { found: version })
}

/// Applies every pending migration atomically.
pub(super) fn apply(
    connection: &mut Connection,
    migrations: &[&str],
) -> Result<Migration, StorageError> {
    let to = migrations.len() as u32;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let from = version_within(&transaction, to)?;
    if from == to {
        return Ok(Migration::Current { version: to });
    }
    for migration in migrations.iter().skip(from as usize) {
        transaction.execute_batch(migration)?;
    }
    transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
    transaction.pragma_update(None, "user_version", to)?;
    transaction.commit()?;
    Ok(if from == 0 {
        Migration::Initialized { to }
    } else {
        Migration::Upgraded { from, to }
    })
}
