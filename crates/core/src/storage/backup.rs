use super::{
    BUSY_TIMEOUT, COPIES, Database, Inspection, StorageError, SystemClock, SystemIds, copies,
    create_private, file_error, is_terminal, migrate, parse_id, settle_name,
};
use crate::paths::DataDirLock;
use protocol::RunId;
use rusqlite::{Connection, OpenFlags, backup::Backup, backup::StepResult};
use std::{
    collections::HashMap,
    fs,
    io::ErrorKind::NotFound,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub(super) const BACKUPS: &str = "backup-";
const DAMAGED: &str = "damaged-";
const UNFINISHED: &str = "unfinished-backup.db";
const RESTORING: &str = "restoring.db";
const RESTORED: &str = "restored-";
const KEPT_DAMAGED: usize = 3;
const SPARE: u64 = 1 << 30;
const HOURLY: usize = 3;
const DAILY: usize = 3;
const LIMIT: u64 = 2 << 30;
const DAY: u64 = 24 * 60 * 60;
const PAGES: i32 = 256;
const PAUSE: Duration = Duration::from_millis(5);
pub const EVERY: Duration = Duration::from_secs(60 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Saved {
    pub path: PathBuf,
    pub taken: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Damage {
    pub why: String,
    pub copy: Option<Saved>,
    pub missing: Option<Missing>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Missing {
    pub tasks: usize,
    pub notes: usize,
    pub older: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Restored {
    pub damaged: PathBuf,
    pub removed: Vec<PathBuf>,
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

fn upgrade(copy: &Path) -> bool {
    let name = copy.file_name().map(|name| name.to_string_lossy());
    name.is_some_and(|name| name.starts_with(COPIES) && name.ends_with(".db"))
}

fn saved(path: &Path) -> Vec<Saved> {
    let mut found = named(path, BACKUPS);
    found.extend(
        copies(path)
            .into_iter()
            .filter(|copy| upgrade(copy))
            .filter_map(|path| {
                let taken = seconds(fs::metadata(&path).ok()?.modified().ok()?);
                Some(Saved { path, taken })
            }),
    );
    found.sort_by_key(|saved| std::cmp::Reverse(saved.taken));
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
    let copy = saved(path).into_iter().find(good);
    Some(Damage {
        why,
        missing: copy
            .as_ref()
            .and_then(|copy| missing(path, &copy.path).ok()),
        copy,
    })
}

fn missing(damaged: &Path, copy: &Path) -> Result<Missing, StorageError> {
    let (damaged, copy) = (open(damaged)?, open(copy)?);
    let read = |connection: &Connection, query: &str| {
        connection
            .prepare(query)?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<HashMap<String, String>, _>>()
    };
    let tasks = "SELECT id, status FROM runs WHERE parent_run IS NULL";
    let notes = "SELECT id, status FROM memories WHERE status IN ('current', 'proposed')";
    let (had, has) = (read(&damaged, tasks)?, read(&copy, tasks)?);
    let (noted, kept) = (read(&damaged, notes)?, read(&copy, notes)?);
    Ok(Missing {
        tasks: had.keys().filter(|id| !has.contains_key(*id)).count(),
        notes: noted.keys().filter(|id| !kept.contains_key(*id)).count(),
        older: had
            .iter()
            .filter(|(id, now)| has.get(*id).is_some_and(|then| then != *now))
            .count(),
    })
}

pub fn restore(lock: &DataDirLock, wanted: &Damage) -> Result<Option<Restored>, StorageError> {
    let path = lock.directory().database_path();
    finish(&path)?;
    if damage(&path).as_ref() != Some(wanted) {
        return Ok(None);
    }
    let restoring = path.with_file_name(RESTORING);
    clean(&restoring)?;
    create_private(&restoring)?;
    if let Some(copy) = &wanted.copy {
        if crate::resource::disk_available(&path).is_some_and(|free| free < size(&copy.path)) {
            return Err(StorageError::Full);
        }
        fs::copy(&copy.path, &restoring).map_err(file_error(&restoring))?;
    } else {
        migrate::apply(&mut Connection::open(&restoring)?, migrate::MIGRATIONS)?;
    }
    #[cfg(debug_assertions)]
    super::crash::point(true, false, "restore copied");
    let (mut replacement, _) =
        Database::open_file(&restoring, Box::new(SystemIds), Box::new(SystemClock))?;
    let stopped = replacement.stop_unfinished()?;
    replacement
        .connection
        .pragma_update(None, "journal_mode", "DELETE")?;
    replacement.connection.close().map_err(|(_, error)| error)?;
    fs::File::open(&restoring)
        .and_then(|file| file.sync_all())
        .map_err(file_error(&restoring))?;
    let last = named(&path, DAMAGED).first().map_or(0, |last| last.taken);
    let now = seconds(SystemTime::now()).max(last + 1);
    #[cfg(debug_assertions)]
    super::crash::point(true, false, "restore checked");
    settle_name(
        &restoring,
        &path.with_file_name(format!("{RESTORED}{now}.db")),
    )?;
    finish(&path)?;
    drop(Database::open(lock)?);
    let removed: Vec<PathBuf> = named(&path, DAMAGED)
        .into_iter()
        .skip(KEPT_DAMAGED)
        .map(|old| old.path)
        .collect();
    for old in &removed {
        clean(old)?;
    }
    Ok(Some(Restored {
        damaged: path.with_file_name(format!("{DAMAGED}{now}.db")),
        removed,
        stopped,
    }))
}

pub(super) fn finish(path: &Path) -> Result<(), StorageError> {
    let Some(ready) = named(path, RESTORED).into_iter().next() else {
        return Ok(());
    };
    let damaged = path.with_file_name(format!("{DAMAGED}{}.db", ready.taken));
    for ending in ["-wal", "-journal", ""] {
        #[cfg(debug_assertions)]
        super::crash::point(true, false, "restore ready");
        let (from, to) = (beside(path, ending), beside(&damaged, ending));
        if !from.try_exists().map_err(file_error(&from))? {
            continue;
        }
        if to.try_exists().map_err(file_error(&to))? {
            remove(&from)?;
        } else {
            settle_name(&from, &to)?;
        }
    }
    remove(&beside(path, "-shm"))?;
    #[cfg(debug_assertions)]
    super::crash::point(true, false, "restore moved");
    settle_name(&ready.path, path)
}

pub fn wait(path: &Path) -> Duration {
    let now = seconds(SystemTime::now());
    named(path, BACKUPS).first().map_or(Duration::ZERO, |last| {
        EVERY.saturating_sub(Duration::from_secs(now.abs_diff(last.taken)))
    })
}

fn size(path: &Path) -> u64 {
    fs::metadata(path).map_or(0, |file| file.len())
}

fn open(path: &Path) -> Result<Connection, StorageError> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    connection.busy_timeout(BUSY_TIMEOUT)?;
    Ok(connection)
}

pub(super) fn copy_into(
    source: &Connection,
    unfinished: &Path,
    pause: Duration,
    stop: impl Fn() -> bool + Clone + Send + 'static,
) -> Result<bool, StorageError> {
    clean(unfinished)?;
    create_private(unfinished)?;
    let mut copy = Connection::open(unfinished)?;
    copy.pragma_update(None, "synchronous", false)?;
    copy.pragma_update(None, "journal_mode", "OFF")?;
    let reading = source.unchecked_transaction()?;
    reading.query_row("SELECT count(*) FROM sqlite_schema", [], |_| Ok(()))?;
    let file = fs::File::open(unfinished).map_err(file_error(unfinished))?;
    let steps = Backup::new(&reading, &mut copy)?;
    loop {
        if stop() {
            return Ok(false);
        }
        if steps.step(PAGES)? == StepResult::Done {
            break;
        }
        #[cfg(debug_assertions)]
        super::crash::point(true, false, "backup pages");
        if !pause.is_zero() {
            file.sync_data().map_err(file_error(unfinished))?;
            std::thread::sleep(pause);
        }
    }
    drop(steps);
    drop(reading);
    copy.pragma_update(None, "journal_mode", "DELETE")?;
    if copy.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = 'deleted_runs')",
        [],
        |row| row.get(0),
    )? {
        copy.execute("DELETE FROM deleted_runs", [])?;
    }
    drop(copy);
    file.sync_all().map_err(file_error(unfinished))?;
    let mut copy = open(unfinished)?;
    let stopped = stop.clone();
    copy.progress_handler(100_000, Some(stopped))?;
    match sound(unfinished, &copy) {
        Err(_) if stop() => Ok(false),
        checked => checked.map(|_| true),
    }
}

pub fn take(
    path: &Path,
    stop: impl Fn() -> bool + Clone + Send + 'static,
) -> Result<Option<PathBuf>, StorageError> {
    let needed = size(path) + size(&beside(path, "-wal"));
    if crate::resource::disk_available(path).is_some_and(|free| free < needed + SPARE) {
        return Err(StorageError::Full);
    }
    let unfinished = path.with_file_name(UNFINISHED);
    let taken = copy_into(&open(path)?, &unfinished, PAUSE, stop)?;
    Ok(taken.then_some(unfinished))
}

pub(super) fn chosen(copies: &[(u64, u64, bool)], limit: u64) -> Vec<bool> {
    let (mut hourly, mut days, mut total) = (0, Vec::new(), 0);
    copies
        .iter()
        .enumerate()
        .map(|(at, &(taken, size, upgrade))| {
            let day = taken / DAY;
            let wanted = upgrade || hourly < HOURLY || days.len() < DAILY && !days.contains(&day);
            let kept = at == 0 || wanted && total + size <= limit;
            if kept {
                total += size;
                match (upgrade, hourly < HOURLY) {
                    (true, _) => {}
                    (false, true) => hourly += 1,
                    (false, false) => days.push(day),
                }
            }
            kept
        })
        .collect()
}

pub fn keep(taken: &Path, alone: bool) -> Result<(), StorageError> {
    let last = named(taken, BACKUPS).first().map_or(0, |last| last.taken);
    let now = seconds(SystemTime::now()).max(last + 1);
    let kept = taken.with_file_name(format!("{BACKUPS}{now}.db"));
    #[cfg(debug_assertions)]
    super::crash::point(true, false, "backup checked");
    settle_name(taken, &kept)?;
    #[cfg(debug_assertions)]
    super::crash::point(true, false, "backup named");
    let spare: Vec<PathBuf> = if alone {
        let damaged = named(taken, DAMAGED).into_iter().map(|old| old.path);
        copies(taken)
            .into_iter()
            .filter(|copy| *copy != kept)
            .chain(damaged)
            .collect()
    } else {
        let all = saved(taken);
        let sizes: Vec<_> = all
            .iter()
            .map(|copy| (copy.taken, size(&copy.path), upgrade(&copy.path)))
            .collect();
        all.into_iter()
            .zip(chosen(&sizes, LIMIT))
            .filter_map(|(copy, kept)| (!kept).then_some(copy.path))
            .collect()
    };
    for old in &spare {
        clean(old)?;
        #[cfg(debug_assertions)]
        super::crash::point(true, false, "backup removed");
    }
    if alone {
        fs::File::open(taken.parent().unwrap_or(Path::new(".")))
            .and_then(|folder| folder.sync_all())
            .map_err(file_error(taken))?;
    }
    Ok(())
}

fn clean(path: &Path) -> Result<(), StorageError> {
    for ending in ["-wal", "-shm", "-journal"] {
        remove(&beside(path, ending))?;
    }
    remove(path)
}

pub(super) fn clear(path: &Path) -> Result<(), StorageError> {
    clean(&path.with_file_name(RESTORING))?;
    clean(&path.with_file_name(UNFINISHED))
}

impl Database {
    pub fn erased(&self) -> Result<bool, StorageError> {
        Ok(self
            .connection
            .query_row("SELECT EXISTS (SELECT 1 FROM deleted_runs)", [], |row| {
                row.get(0)
            })?)
    }

    pub fn compact(&self) -> Result<(), StorageError> {
        self.connection.execute_batch("VACUUM")?;
        self.connection
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn settled(&self) -> Result<(), StorageError> {
        self.connection.execute("DELETE FROM deleted_runs", [])?;
        Ok(())
    }

    pub fn unsaved(&self, path: &Path) -> Result<bool, StorageError> {
        let last = "SELECT coalesce(max(cursor), 0) FROM events
             WHERE json_extract(kind_json, '$.type') NOT IN ('daemon_started', 'daemon_stopped')";
        let now: i64 = self.connection.query_row(last, [], |row| row.get(0))?;
        let then = |copy: &Saved| -> Result<i64, StorageError> {
            Ok(open(&copy.path)?.query_row(last, [], |row| row.get(0))?)
        };
        let copy = named(path, BACKUPS).into_iter().next();
        Ok(now > copy.and_then(|copy| then(&copy).ok()).unwrap_or(0))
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
