//! The single authoritative SQLite database: WAL, foreign keys, `synchronous=FULL`.
//! Acknowledged commits survive process crashes; power loss depends on the disk honoring fsync.

mod activity;
mod agents;
mod attach;
pub mod backup;
mod browse;
mod budget;
mod check;
mod claim;
mod continuation;
#[cfg(debug_assertions)]
mod crash;
mod decisions;
mod delegate;
mod delete;
mod draft;
mod dream;
mod edits;
mod events;
mod execution;
mod finish;
mod folders;
mod freshness;
pub(crate) mod graph;
mod history;
mod kept;
mod learn;
pub(crate) mod learned_relations;
mod lens;
mod memory;
mod migrate;
mod notice;
mod objective;
mod origin;
mod parked;
mod permit;
mod policy;
mod progress;
mod recall;
mod redo;
pub(crate) use check::Due;
pub(crate) use decisions::{Choice, Named, Proof, Recorded};
pub(crate) use draft::Finished;
pub use draft::{Draft, DraftStep, Drafted};
pub(crate) use permit::{Permit, Why};
pub use redo::Redo;
mod recover;
mod repair;
mod replies;
mod runs;
mod seen;
pub(crate) use seen::merge as three_way;
mod sessions;
mod web;
pub(crate) use web::Browsed;
mod snapshot;
mod sources;
mod store;
#[cfg(test)]
mod tests;
mod transcript;
mod trust;
mod workspaces;

pub use attach::{Attached, Step, Unread};
pub use budget::Limit;
pub use claim::{LEASE, Next};
pub use delegate::{MAX_CHILDREN, MAX_DEPTH};
pub use edits::{Known as KnownFiles, Latest, Open, OwnEdit};
pub use execution::{
    Committed, EXCESS_CALLS, Entry, Execution, Gate, RunConfig, ToolRecord, ToolRequest,
};
pub use freshness::{MAX_REDOS, Observed, Owner, Repair};
pub use kept::{Claim, Kept, MAX_KEPT, Read};
pub use learn::{Candidate, Dream, Known, LearnJob, Published};
pub use migrate::{Migration, SCHEMA_VERSION};
pub(crate) use objective::{needle, unlabelled};
pub use policy::Authorization;
pub use recall::{Recall, Recalled};
pub use replies::Written;
pub use runs::MAX_PENDING_RUNS;
pub(crate) use runs::is_terminal;
pub use snapshot::{Begin, Block, Earlier, Snapshot};
pub use sources::NoteSource;
pub(crate) use sources::moved;
pub use store::Store;
pub(crate) use workspaces::separate_copy;

use crate::{
    clock::{Clock, SystemClock},
    id::{IdSource, SystemIds},
    paths::DataDirLock,
};
use protocol::{ErrorKind, EventCursor, Timestamp, state::InvalidTransition};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};
use std::{
    cell::Cell,
    fs::OpenOptions,
    io,
    ops::Deref,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    str::FromStr,
    sync::{
        Arc,
        atomic::{AtomicI32, Ordering},
    },
    time::Duration,
};
use tokio::sync::watch;
use uuid::Uuid;

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{}", told(.0))]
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
    #[error("stored value is invalid: {0}")]
    Value(String),
    #[error(transparent)]
    Transition(#[from] InvalidTransition),
    /// The attempt no longer owns the run; its output must be discarded.
    #[error("the run was cancelled or taken over")]
    Superseded,
    /// A request that is understood but not allowed.
    #[error("{message}")]
    Rejected { kind: ErrorKind, message: String },
    #[error("the storage worker has stopped")]
    Closed,
    #[error("the disk is almost full")]
    Full,
}

fn broken(error: &rusqlite::Error) -> bool {
    use rusqlite::ffi::ErrorCode::{DatabaseCorrupt, NotADatabase};
    matches!(
        error.sqlite_error_code(),
        Some(DatabaseCorrupt | NotADatabase)
    )
}

fn told(error: &rusqlite::Error) -> String {
    match broken(error) {
        true => format!(
            "Ren's saved data is damaged ({error}). Run `ren shutdown`, then `ren`: it checks \
             the data and offers the last saved copy, and the damaged file is kept"
        ),
        false => format!("database error: {error}"),
    }
}

impl StorageError {
    pub fn is_damage(&self) -> bool {
        match self {
            Self::Corrupt(_) => true,
            Self::Sqlite(error) => broken(error),
            _ => false,
        }
    }

    fn rejected(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self::Rejected {
            kind,
            message: message.into(),
        }
    }
}

fn parse_id<T: FromStr>(text: String) -> Result<T, StorageError> {
    text.parse().map_err(|_| StorageError::Value(text))
}

#[derive(Debug)]
pub struct Database {
    connection: Connection,
    ids: Box<dyn IdSource>,
    clock: Box<dyn Clock>,
    changes: watch::Sender<EventCursor>,
    repair: Repair,
    graph_steps: Arc<AtomicI32>,
    learning: std::collections::HashMap<protocol::SessionId, learn::Part>,
}

/// One `BEGIN IMMEDIATE` transaction with the identifier and time sources.
#[derive(Debug)]
pub struct Tx<'a> {
    transaction: Transaction<'a>,
    ids: &'a dyn IdSource,
    clock: &'a dyn Clock,
    last_event: Cell<Option<EventCursor>>,
    repair: Repair,
    graph_steps: &'a AtomicI32,
}

impl Tx<'_> {
    pub fn new_id(&self) -> Uuid {
        self.ids.next_uuid()
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn repair(&self) -> Repair {
        self.repair
    }
}

impl<'a> Deref for Tx<'a> {
    type Target = Transaction<'a>;

    fn deref(&self) -> &Self::Target {
        &self.transaction
    }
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
        Self::open_with(lock, Box::new(SystemIds), Box::new(SystemClock))
    }

    pub fn open_with(
        lock: &DataDirLock,
        ids: Box<dyn IdSource>,
        clock: Box<dyn Clock>,
    ) -> Result<(Self, Migration), StorageError> {
        let path = lock.directory().database_path();
        backup::finish(&path)?;
        let opened = Self::open_file(&path, ids, clock)?;
        backup::clear(&path)?;
        Ok(opened)
    }

    fn open_file(
        path: &Path,
        ids: Box<dyn IdSource>,
        clock: Box<dyn Clock>,
    ) -> Result<(Self, Migration), StorageError> {
        create_private(path)?;
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(BUSY_TIMEOUT)?;
        // Classify before any pragma that would modify a file belonging to something else.
        let version = backup::sound(path, &connection)?;
        if version > 0 && version < SCHEMA_VERSION {
            keep_copy(&connection, path, version)?;
        }
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let migration = migrate::apply(&mut connection, migrate::MIGRATIONS)?;
        let graph_steps = Arc::new(AtomicI32::new(-1));
        let budget = Arc::clone(&graph_steps);
        connection.progress_handler(
            1000,
            Some(move || {
                let left = budget.load(Ordering::Relaxed);
                left >= 0 && (left == 0 || budget.fetch_sub(1, Ordering::Relaxed) <= 1)
            }),
        )?;
        let mut database = Self {
            connection,
            ids,
            clock,
            changes: watch::Sender::new(EventCursor::START),
            repair: Repair::default(),
            graph_steps,
            learning: std::collections::HashMap::new(),
        };
        database.review_untrusted()?;
        Ok((database, migration))
    }

    pub fn set_repair(&mut self, repair: Repair) {
        self.repair = repair;
    }

    /// The cursor of the latest committed event.
    pub fn changes(&self) -> watch::Receiver<EventCursor> {
        self.changes.subscribe()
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
        let version = backup::sound(path, &connection)?;
        Ok(if version == SCHEMA_VERSION {
            Inspection::Current
        } else {
            Inspection::UpgradePending { from: version }
        })
    }

    /// Runs `change` in a `BEGIN IMMEDIATE` transaction, committing only if it succeeds.
    pub fn write<T>(
        &mut self,
        change: impl FnOnce(&Tx<'_>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        let transaction = Tx {
            transaction: self
                .connection
                .transaction_with_behavior(TransactionBehavior::Immediate)?,
            ids: &*self.ids,
            clock: &*self.clock,
            last_event: Cell::new(None),
            repair: self.repair,
            graph_steps: &self.graph_steps,
        };
        #[cfg(debug_assertions)]
        let (step, before) = (
            std::any::type_name_of_val(&change),
            transaction.transaction.total_changes(),
        );
        let value = change(&transaction)?;
        let last_event = transaction.last_event.get();
        #[cfg(debug_assertions)]
        let written = transaction.transaction.total_changes() != before;
        #[cfg(debug_assertions)]
        crash::point(written, false, step);
        transaction.transaction.commit()?;
        #[cfg(debug_assertions)]
        crash::point(written, true, step);
        // Announced only after the commit, so a woken reader sees the change.
        if let Some(cursor) = last_event {
            self.changes.send_replace(cursor);
        }
        Ok(value)
    }
}

const COPIES: &str = "before-schema-";

fn copies(path: &Path) -> Vec<PathBuf> {
    let Some(entries) = path.parent().and_then(|dir| std::fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with(COPIES) && name != "before-schema-unfinished")
                || name.starts_with(backup::BACKUPS)
        })
        .map(|entry| entry.path())
        .collect()
}

fn file_error(path: &Path) -> impl FnOnce(io::Error) -> StorageError {
    let path = path.to_owned();
    move |source| StorageError::File { path, source }
}

fn settle_name(from: &Path, to: &Path) -> Result<(), StorageError> {
    std::fs::rename(from, to)
        .and_then(|()| std::fs::File::open(to.parent().unwrap_or(Path::new("."))))
        .and_then(|folder| folder.sync_all())
        .map_err(file_error(to))
}

fn keep_copy(connection: &Connection, path: &Path, version: u32) -> Result<(), StorageError> {
    let unfinished = path.with_file_name(format!("{COPIES}unfinished"));
    backup::copy_into(connection, &unfinished, Duration::ZERO, || false)?;
    let copy = format!("{COPIES}{SCHEMA_VERSION}-was-{version}.db");
    settle_name(&unfinished, &path.with_file_name(copy))
}

/// SQLite gives its WAL and shared-memory files the same mode as the database.
fn create_private(path: &Path) -> Result<(), StorageError> {
    let file = |source| file_error(path)(source);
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
