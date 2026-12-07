//! The single authoritative SQLite database: WAL, foreign keys, `synchronous=FULL`.
//! Acknowledged commits survive process crashes; power loss depends on the disk honoring fsync.

mod events;
mod migrate;
#[cfg(test)]
mod tests;

pub use migrate::{Migration, SCHEMA_VERSION};

use crate::paths::DataDirLock;
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{
    fs::OpenOptions,
    io,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("cannot prepare database file {path}: {source}")]
    File { path: PathBuf, source: io::Error },
    #[error(
        "database schema {found} is newer than this build supports ({SCHEMA_VERSION}); upgrade Ren"
    )]
    TooNew { found: i64 },
    #[error("the database file is not a Ren database; it was left unchanged")]
    Foreign,
    #[error("database integrity check failed: {0}")]
    Corrupt(String),
    #[error("stored record is invalid: {0}")]
    Record(#[from] serde_json::Error),
    #[error("stored identifier is invalid: {0}")]
    Identifier(String),
}

#[derive(Debug)]
pub struct Database {
    connection: Connection,
}

/// What a read-only look at the database found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Inspection {
    Missing,
    Current,
    UpgradePending { from: u32 },
}

impl Database {
    /// Opens, creating or upgrading as needed. Requires daemon ownership of the data directory.
    pub fn open(lock: &DataDirLock) -> Result<(Self, Migration), StorageError> {
        let path = lock.directory().database_path();
        create_private(&path)?;
        let mut connection = Connection::open(&path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        // Classify before any pragma that would modify a file belonging to something else.
        migrate::version(&connection)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let migration = migrate::apply(&mut connection, migrate::MIGRATIONS)?;
        Ok((Self { connection }, migration))
    }

    /// Examines the database without creating or upgrading it.
    pub fn inspect(path: &Path) -> Result<Inspection, StorageError> {
        if !path.try_exists().map_err(|source| StorageError::File {
            path: path.to_owned(),
            source,
        })? {
            return Ok(Inspection::Missing);
        }
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        let version = migrate::version(&connection)?;
        let check: String = connection.query_row("PRAGMA quick_check", [], |row| row.get(0))?;
        if check != "ok" {
            return Err(StorageError::Corrupt(check));
        }
        Ok(if version == SCHEMA_VERSION {
            Inspection::Current
        } else {
            Inspection::UpgradePending { from: version }
        })
    }

    /// Runs `change` in a `BEGIN IMMEDIATE` transaction, committing only if it succeeds.
    pub fn write<T>(
        &mut self,
        change: impl FnOnce(&Transaction<'_>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let value = change(&transaction)?;
        transaction.commit()?;
        Ok(value)
    }
}

/// SQLite gives its WAL and shared-memory files the same mode as the database.
fn create_private(path: &Path) -> Result<(), StorageError> {
    let file = |source| StorageError::File {
        path: path.to_owned(),
        source,
    };
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(path)
        .map_err(file)?
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .map_err(file)
}
