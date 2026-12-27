use super::{
    COPIES, Database, Inspection, StorageError, copies, copy_into, create_private, file_error,
    is_terminal, migrate, parse_id, settle_name,
};
use crate::paths::DataDirLock;
use protocol::RunId;
use rusqlite::Connection;
use std::{
    fs,
    io::ErrorKind::NotFound,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const BACKUPS: &str = "backup-";
const DAMAGED: &str = "damaged-";
const UNFINISHED: &str = "unfinished-backup.db";
const RESTORING: &str = "restoring.db";
const SPARE: u64 = 1 << 30;
const KEEP: usize = 3;
const EVERY: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub path: PathBuf,
    pub taken: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damage {
    pub why: String,
    pub copy: Option<Saved>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    pub damaged: PathBuf,
    pub stopped: usize,
}

fn seconds(at: SystemTime) -> u64 {
    at.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

fn named(path: &Path, start: &str) -> Vec<Saved> {
    let Some(entries) = path.parent().and_then(|dir| fs::read_dir(dir).ok()) else {
        return Vec::new();
    };
    let mut found: Vec<Saved> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let taken = name.to_str()?.strip_prefix(start)?.strip_suffix(".db")?;
            Some(Saved {
                taken: taken.parse().ok()?,
                path: entry.path(),
            })
        })
        .collect();
    found.sort_by_key(|saved| std::cmp::Reverse(saved.taken));
    found
}

fn saved(path: &Path) -> Vec<Saved> {
    let mut found = named(path, BACKUPS);
    let mut upgrades: Vec<Saved> = copies(path)
        .into_iter()
        .filter(|copy| {
            let name = copy.file_name().map(|name| name.to_string_lossy());
            name.is_some_and(|name| name.starts_with(COPIES) && name.ends_with(".db"))
        })
        .filter_map(|path| {
            let taken = seconds(fs::metadata(&path).ok()?.modified().ok()?);
            Some(Saved { path, taken })
        })
        .collect();
    upgrades.sort_by_key(|saved| std::cmp::Reverse(saved.taken));
    found.extend(upgrades);
    found
}

fn remove(path: &Path) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Err(source) if source.kind() != NotFound => Err(file_error(path)(source)),
        _ => Ok(()),
    }
}

fn beside(path: &Path, ending: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(ending);
    name.into()
}

pub(super) fn sound(path: &Path, connection: &Connection) -> Result<u32, StorageError> {
    let kept = || !saved(path).is_empty();
    if fs::metadata(path).is_ok_and(|file| file.len() == 0) && kept() {
        return Err(StorageError::Corrupt("the file is empty".to_owned()));
    }
    let version = match migrate::version(connection) {
        Err(StorageError::Foreign) if kept() => {
            Err(StorageError::Corrupt("the file is not Ren's".to_owned()))
        }
        other => other,
    }?;
    let found: String = connection.query_row("PRAGMA integrity_check(1)", [], |row| row.get(0))?;
    match found.as_str() {
        "ok" => Ok(version),
        _ => Err(StorageError::Corrupt(found)),
    }
}

pub fn damage(path: &Path) -> Option<Damage> {
    let why = match Database::inspect(path) {
        Err(error) if error.is_damage() => error.to_string(),
        _ => return None,
    };
    let good = |saved: &Saved| {
        matches!(
            Database::inspect(&saved.path),
            Ok(Inspection::Current | Inspection::UpgradePending { .. })
        )
    };
    Some(Damage {
        why,
        copy: saved(path).into_iter().find(good),
    })
}

pub fn restore(lock: &DataDirLock, wanted: &Damage) -> Result<Option<Restored>, StorageError> {
    let path = lock.directory().database_path();
    if damage(&path).as_ref() != Some(wanted) {
        return Ok(None);
    }
    let earlier = named(&path, DAMAGED);
    let now = seconds(SystemTime::now()).max(earlier.first().map_or(0, |last| last.taken + 1));
    let damaged = path.with_file_name(format!("{DAMAGED}{now}.db"));
    let restoring = path.with_file_name(RESTORING);
    remove(&restoring)?;
    if let Some(copy) = &wanted.copy {
        create_private(&restoring)?;
        fs::copy(&copy.path, &restoring).map_err(file_error(&copy.path))?;
        fs::File::open(&restoring)
            .and_then(|file| file.sync_all())
            .map_err(file_error(&restoring))?;
    }
    remove(&beside(&path, "-shm"))?;
    let log = beside(&path, "-wal");
    if log.exists() {
        settle_name(&log, &beside(&damaged, "-wal"))?;
    }
    if wanted.copy.is_none() {
        settle_name(&path, &damaged)?;
    } else {
        if fs::hard_link(&path, &damaged).is_err() {
            settle_name(&path, &damaged)?;
        }
        settle_name(&restoring, &path)?;
    }
    for old in earlier {
        remove(&beside(&old.path, "-wal"))?;
        remove(&old.path)?;
    }
    let (mut database, _) = Database::open(lock)?;
    Ok(Some(Restored {
        damaged,
        stopped: database.stop_unfinished()?,
    }))
}

pub fn wait(path: &Path) -> Duration {
    let now = seconds(SystemTime::now());
    named(path, BACKUPS).first().map_or(Duration::ZERO, |last| {
        EVERY.saturating_sub(Duration::from_secs(now.abs_diff(last.taken)))
    })
}

pub fn fits(path: &Path) -> bool {
    let size = |path: &Path| fs::metadata(path).map_or(0, |file| file.len());
    let needed = size(path) + size(&beside(path, "-wal"));
    crate::resource::disk_available(path).is_none_or(|free| free > 2 * needed + SPARE)
}

pub fn take(path: &Path) -> Result<PathBuf, StorageError> {
    let unfinished = path.with_file_name(UNFINISHED);
    let source = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    source.busy_timeout(super::BUSY_TIMEOUT)?;
    copy_into(&source, &unfinished)?;
    let copy =
        Connection::open_with_flags(&unfinished, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    sound(&unfinished, &copy)?;
    Ok(unfinished)
}

pub(super) fn clear(path: &Path) -> Result<(), StorageError> {
    remove(&path.with_file_name(RESTORING))?;
    remove(&path.with_file_name(UNFINISHED))
}

impl Database {
    pub fn erasures(&self) -> u64 {
        self.erasures
    }

    pub fn keep_backup(&mut self, taken: &Path, erasures: u64) -> Result<bool, StorageError> {
        if erasures != self.erasures {
            remove(taken)?;
            return Ok(false);
        }
        let earlier = named(taken, BACKUPS);
        let now = seconds(SystemTime::now()).max(earlier.first().map_or(0, |last| last.taken + 1));
        settle_name(taken, &taken.with_file_name(format!("{BACKUPS}{now}.db")))?;
        for old in earlier.into_iter().skip(KEEP - 1) {
            remove(&old.path)?;
        }
        Ok(true)
    }

    pub(super) fn erase_damaged(path: &Path) -> Result<(), StorageError> {
        for old in named(path, DAMAGED) {
            remove(&beside(&old.path, "-wal"))?;
            remove(&old.path)?;
        }
        Ok(())
    }

    fn stop_unfinished(&mut self) -> Result<usize, StorageError> {
        let open: Vec<RunId> = {
            let mut statement = self.connection.prepare(
                "SELECT id FROM runs WHERE status IN ('queued', 'running', 'waiting')
                 ORDER BY parent_run IS NOT NULL, rowid DESC",
            )?;
            let found = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            found.into_iter().map(parse_id).collect::<Result<_, _>>()?
        };
        let mut stopped = 0;
        for run in open {
            let view = self.run(run)?;
            if !is_terminal(view.status) {
                self.cancel(run)?;
                stopped += usize::from(view.parent.is_none());
            }
        }
        Ok(stopped)
    }
}
