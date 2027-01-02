use super::*;
use crate::storage::backup::{self, Damage};
use rusqlite::config::DbConfig;
use std::{
    fs,
    io::Write as _,
    os::unix::{
        fs::{FileExt, MetadataExt as _},
        process::ExitStatusExt as _,
    },
    process::Command,
    time::Instant,
};

fn backed_up(path: &Path) -> Result<bool, StorageError> {
    let Some(taken) = backup::take(path, || false)? else {
        return Ok(false);
    };
    backup::keep(&taken, false).map(|()| true)
}

pub(super) fn replaced(database: &Database, path: &Path) -> Result<(), StorageError> {
    database.compact()?;
    let taken = backup::take(path, || false)?.ok_or(StorageError::Closed)?;
    backup::keep(&taken, true)?;
    database.settled()
}

fn note(database: &mut Database, key: &str) -> Result<(), StorageError> {
    database.write(|tx| {
        tx.execute("INSERT INTO revisions VALUES (?1, 7)", [key])?;
        Ok(())
    })
}

fn fill(database: &Database) -> Result<(), StorageError> {
    Ok(database.connection.execute_batch(
        "CREATE TABLE filler (body); INSERT INTO filler VALUES (zeroblob(5000000));",
    )?)
}

fn holds(database: &Database, key: &str) -> Result<bool, StorageError> {
    Ok(database.connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM revisions WHERE key = ?1)",
        [key],
        |row| row.get(0),
    )?)
}

fn ruin(path: &Path) -> std::io::Result<()> {
    let file = fs::OpenOptions::new().write(true).open(path)?;
    let pages = file.metadata()?.len() / 4096;
    for page in 1..pages {
        file.write_all_at(&[0xA5; 512], page * 4096)?;
    }
    Ok(())
}

fn names(path: &Path, start: &str) -> std::io::Result<Vec<String>> {
    let mut found: Vec<String> = fs::read_dir(path.parent().unwrap_or(path))?
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(start))
        .collect();
    found.sort();
    Ok(found)
}

fn found(path: &Path) -> Result<Damage, &'static str> {
    backup::damage(path).ok_or("the damage was not seen")
}

#[test]
fn a_damaged_database_is_refused_and_the_newest_good_copy_comes_back() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    note(&mut database, "first")?;
    assert!(backed_up(&path)?);
    note(&mut database, "second")?;
    assert!(backed_up(&path)?);
    note(&mut database, "third")?;
    assert!(backed_up(&path)?);
    drop(database);
    assert_eq!(backup::damage(&path), None);

    let kept = names(&path, "backup-")?;
    ruin(&path.with_file_name(&kept[2]))?;
    ruin(&path)?;
    let error = Database::open(&lock).err().ok_or("opened a damaged file")?;
    assert!(error.is_damage(), "{error}");
    fs::write(path.with_file_name("ren.db-wal"), "left by the old one")?;

    let damage = found(&path)?;
    assert_eq!(damage.missing, None, "nothing can be read");
    let copy = damage.copy.as_ref().ok_or("no copy")?;
    assert_eq!(copy.path, path.with_file_name(&kept[1]));
    let restored = backup::restore(&lock, &damage)?.ok_or("nothing restored")?;
    assert!(restored.damaged.exists());
    let (database, _) = Database::open(&lock)?;
    assert!(holds(&database, "first")? && holds(&database, "second")?);
    assert!(!holds(&database, "third")?);
    assert_eq!(backup::restore(&lock, &damage)?, None, "only once");
    Ok(())
}

#[test]
fn every_kind_of_damage_is_seen() -> TestResult {
    type Harm = fn(&Path) -> std::io::Result<()>;
    let harms: [(&str, Harm); 5] = [
        ("pages", ruin),
        ("emptied", |path| fs::write(path, "")),
        ("header", |path| {
            let file = fs::OpenOptions::new().write(true).open(path)?;
            file.write_all_at(&[0; 100], 0)
        }),
        ("cut short", |path| {
            let file = fs::OpenOptions::new().write(true).open(path)?;
            file.set_len(file.metadata()?.len() / 2)
        }),
        ("replaced", |path| {
            fs::File::create(path)?.write_all(&[b'x'; 9000])
        }),
    ];
    for (name, harm) in harms {
        let (_temp, lock) = data()?;
        let path = lock.directory().database_path();
        let (mut database, _) = Database::open(&lock)?;
        note(&mut database, "kept")?;
        backed_up(&path)?;
        drop(database);
        harm(&path)?;
        let refused = Database::open(&lock).err().ok_or(name)?;
        assert!(refused.is_damage(), "{name}: {refused}");
        let damage = found(&path)?;
        assert!(damage.copy.is_some(), "{name}");
        backup::restore(&lock, &damage)?.ok_or(name)?;
        assert!(holds(&Database::open(&lock)?.0, "kept")?, "{name}");
    }
    Ok(())
}

#[test]
fn without_a_good_copy_a_fresh_start_keeps_the_damaged_file() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    note(&mut database, "lost")?;
    drop(database);
    ruin(&path)?;
    let bytes = fs::read(&path)?;
    let damage = found(&path)?;
    assert_eq!(damage.copy, None);
    let restored = backup::restore(&lock, &damage)?.ok_or("nothing done")?;
    assert_eq!(fs::read(restored.damaged)?, bytes);
    assert!(!holds(&Database::open(&lock)?.0, "lost")?);
    Ok(())
}

#[test]
fn a_few_backups_are_kept_and_the_next_waits_an_hour() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    assert!(backup::wait(&path).is_zero());
    let day = |number: u64| path.with_file_name(format!("backup-{}.db", number * 86_400));
    for number in [100, 101, 102, 103] {
        fs::write(day(number), "older")?;
    }
    let mut seen = Vec::new();
    for _ in 0..5 {
        assert!(backed_up(&path)?);
        let mut all = names(&path, "backup-")?;
        all.sort_by_key(|name| name.len());
        seen.extend(all.pop());
    }
    let mut kept = names(&path, "backup-")?;
    kept.sort_by_key(|name| std::cmp::Reverse(name.len()));
    assert_eq!(kept.len(), 6, "{kept:?}");
    assert_eq!(kept[..4], seen[1..], "three newest and the last of today");
    assert!(day(103).exists() && day(102).exists() && !day(101).exists());
    assert!(backup::wait(&path) > Duration::from_secs(59 * 60));
    let mode = fs::metadata(path.with_file_name(&seen[4]))?.permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);

    assert!(!database.unsaved(&path)?);
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    database.setup(Path::new("/w"), &model, true)?;
    assert!(database.unsaved(&path)?);
    Ok(())
}

#[test]
fn old_backups_go_when_together_they_are_too_big_but_never_the_newest() {
    let hour = 3600;
    let hourly = |size| -> Vec<_> {
        (0..5)
            .map(|at| (900_000 - at * hour, size, false))
            .collect()
    };
    assert_eq!(
        backup::chosen(&hourly(10), 100),
        [true, true, true, true, false]
    );
    assert_eq!(
        backup::chosen(&hourly(10), 25),
        [true, true, false, false, false]
    );
    assert_eq!(
        backup::chosen(&hourly(10), 5),
        [true, false, false, false, false]
    );
    let upgrades = [(9, 10, false), (8, 10, true), (7, 10, true)];
    assert_eq!(backup::chosen(&upgrades, 20), [true, true, false]);
}

#[test]
fn a_backup_holds_one_moment_even_while_more_is_written() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    note(&mut database, "before")?;
    fill(&database)?;
    let (send, wrote) = std::sync::mpsc::channel();
    let (go, asked) = std::sync::mpsc::channel::<()>();
    let taken = std::thread::scope(|scope| {
        scope.spawn(move || {
            for number in 0.. {
                if asked.recv().is_err() {
                    break;
                }
                let done = note(&mut database, &format!("during {number}")).is_ok();
                if send.send(done).is_err() {
                    break;
                }
            }
        });
        let source = Connection::open(&path)?;
        let unfinished = path.with_file_name("unfinished-backup.db");
        let steps = std::sync::Arc::new(std::sync::Mutex::new((go, wrote)));
        let inside = std::sync::Arc::clone(&steps);
        let stop = move || {
            let Ok(steps) = inside.lock() else {
                return true;
            };
            steps.0.send(()).is_err() || steps.1.recv() != Ok(true)
        };
        backup::copy_into(&source, &unfinished, Duration::ZERO, stop).map(|done| (done, unfinished))
    })?;
    assert!(taken.0, "writing stopped the backup");
    let copy = Connection::open(&taken.1)?;
    let count = |connection: &Connection, name: &str| {
        connection.query_row(
            "SELECT count(*) FROM revisions WHERE key LIKE ?1",
            [name],
            |row| row.get::<_, u32>(0),
        )
    };
    assert_eq!((count(&copy, "before")?, count(&copy, "during%")?), (1, 0));
    assert!(count(&Connection::open(&path)?, "during%")? > 0);
    Ok(())
}

#[test]
fn a_stopped_or_failed_backup_leaves_the_older_ones_alone() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    note(&mut database, "kept")?;
    assert!(backed_up(&path)?);
    let kept = names(&path, "backup-")?;
    assert_eq!(backup::take(&path, || true)?, None);
    drop(database);
    ruin(&path)?;
    assert!(
        backup::take(&path, || false).is_err(),
        "a damaged copy passed"
    );
    assert_eq!(names(&path, "backup-")?, kept);
    let copy = path.with_file_name(&kept[0]);
    let found = Database::inspect(&copy)?;
    assert_eq!(found, crate::storage::Inspection::Current);
    Ok(())
}

#[test]
fn a_crash_at_any_step_of_a_backup_loses_nothing_and_still_erases() -> TestResult {
    let program = std::env::current_exe()?;
    let mut crashes = 0;
    for step in 1..200 {
        for moment in ["before", "after"] {
            let (temp, lock) = data()?;
            let path = lock.directory().database_path();
            {
                let (mut database, _) = Database::open(&lock)?;
                note(&mut database, "kept")?;
                note(&mut database, "saffron")?;
                fill(&database)?;
            }
            for _ in 0..3 {
                assert!(backed_up(&path)?);
            }
            fs::write(path.with_file_name("damaged-5.db"), "saffron")?;
            drop(lock);
            let child = Command::new(&program)
                .args(["--exact", "--ignored", "storage::tests::backup::crashing"])
                .env("REN_CRASH_AT", format!("{step}:{moment}"))
                .env("REN_CRASH_IN", path.parent().ok_or("no folder")?)
                .current_dir(temp.path())
                .output()?;
            let crashed = child.status.signal() == Some(6);
            assert!(crashed || child.status.success(), "{child:?}");
            crashes += u32::from(crashed);

            let lock = DataDir::resolve(Some(path.parent().ok_or("no folder")?.into()), |_| None)?
                .lock()?;
            let mut sound = 0;
            for name in names(&path, "backup-")? {
                Database::inspect(&path.with_file_name(&name))?;
                sound += 1;
            }
            assert!(sound > 0, "{step} {moment}: no backup is left");
            let (database, _) = Database::open(&lock)?;
            assert!(holds(&database, "kept")?);
            assert!(names(&path, "unfinished-backup")?.is_empty());
            let gone = !holds(&database, "saffron")?;
            assert!(gone || crashed);
            if gone && database.erased()? {
                replaced(&database, &path)?;
            }
            if gone {
                for file in fs::read_dir(path.parent().ok_or("no folder")?)?.flatten() {
                    let bytes = fs::read(file.path())?;
                    assert!(
                        !bytes.windows(7).any(|at| at == b"saffron"),
                        "{step} {moment}: {:?} still has it",
                        file.path()
                    );
                }
            }
            drop(temp);
            if !crashed && moment == "before" {
                assert!(crashes > 8, "only {crashes} crashes");
                return Ok(());
            }
        }
    }
    Err("it never finished".into())
}

#[test]
#[ignore = "run by the crash test, which stops it part way"]
fn crashing() -> TestResult {
    let Some(folder) = std::env::var_os("REN_CRASH_IN") else {
        return Ok(());
    };
    let lock = DataDir::resolve(Some(folder.into()), |_| None)?.lock()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    database.scrub(|tx| {
        tx.execute("DELETE FROM revisions WHERE key = 'saffron'", [])?;
        Ok(())
    })?;
    replaced(&database, &path)?;
    Ok(())
}

#[test]
#[ignore = "a measurement: writes about a gigabyte to TMPDIR"]
fn how_long_writes_wait_during_a_backup() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    let size: u32 = std::env::var("REN_BACKUP_MB").map_or(Ok(1024), |size| size.parse())?;
    database
        .connection
        .execute_batch("CREATE TABLE filler (body BLOB); PRAGMA wal_autocheckpoint = 1000;")?;
    for _ in 0..size / 64 {
        database.connection.execute(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 16384)
             INSERT INTO filler SELECT randomblob(3900) FROM n",
            [],
        )?;
    }
    let mut waits = |keep_going: &dyn Fn(usize) -> bool| -> Result<Vec<Duration>, StorageError> {
        let mut waits = Vec::new();
        while keep_going(waits.len()) {
            let began = Instant::now();
            database.write(|tx| {
                tx.execute(
                    "INSERT OR REPLACE INTO revisions VALUES (?1, 7)",
                    [format!("{}", waits.len() % 1000)],
                )?;
                Ok(())
            })?;
            waits.push(began.elapsed());
            std::thread::sleep(Duration::from_millis(5));
        }
        waits.sort();
        Ok(waits)
    };
    let say = |name: &str, waits: &[Duration]| {
        let at = |part: usize| waits[(waits.len() - 1) * part / 1000].as_secs_f64() * 1000.0;
        println!(
            "{name}: {} writes, middle {:.1} ms, 99% {:.1} ms, longest {:.1} ms",
            waits.len(),
            at(500),
            at(990),
            at(1000)
        );
    };
    say("no backup", &waits(&|done| done < 1000)?);
    let finished = std::sync::atomic::AtomicBool::new(false);
    let began = Instant::now();
    let during = std::thread::scope(|scope| {
        scope.spawn(|| {
            let done = backed_up(&path);
            println!("backup {done:?} in {:.1} s", began.elapsed().as_secs_f64());
            finished.store(true, std::sync::atomic::Ordering::SeqCst);
        });
        waits(&|_| !finished.load(std::sync::atomic::Ordering::SeqCst))
    })?;
    say("during a backup", &during);
    let log = fs::metadata(path.with_file_name("ren.db-wal"))?.len();
    println!("write log {:.1} MB", log as f64 / 1e6);
    Ok(())
}

#[test]
fn an_unfinished_task_in_the_copy_does_not_start_again_by_itself() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = database.setup(Path::new("/w"), &model, true)?.id;
    let main = AgentName::try_from("main".to_owned())?;
    let task = TaskText::try_from("tidy up".to_owned())?;
    let request = RequestId::new(Uuid::from_u128(9));
    let (run, _) = database.submit(workspace, &main, &task, request)?;
    backed_up(&path)?;
    drop(database);
    let (mut database, _) = Database::open(&lock)?;
    database.cancel(run)?;
    let task = TaskText::try_from("made later".to_owned())?;
    let request = RequestId::new(Uuid::from_u128(10));
    database.submit(workspace, &main, &task, request)?;
    database.connection.execute_batch(
        "CREATE TABLE zz (body); INSERT INTO zz VALUES (zeroblob(400000));
         PRAGMA wal_checkpoint(TRUNCATE);",
    )?;
    let page: u32 = database.connection.query_row(
        "SELECT rootpage FROM sqlite_schema WHERE name = 'zz'",
        [],
        |row| row.get(0),
    )?;
    drop(database);
    let file = fs::OpenOptions::new().write(true).open(&path)?;
    file.write_all_at(&[0xA5; 4096], u64::from(page - 1) * 4096)?;
    let damage = found(&path)?;
    let missing = damage.missing.ok_or("the damaged file was not read")?;
    assert_eq!((missing.tasks, missing.notes, missing.older), (1, 0, 1));
    let restored = backup::restore(&lock, &damage)?.ok_or("nothing restored")?;
    assert_eq!(restored.stopped, 1);
    let (database, _) = Database::open(&lock)?;
    assert_eq!(database.run(run)?.status, RunState::Cancelled);
    assert!(database.agents_with_work()?.is_empty());
    Ok(())
}

#[test]
fn damage_met_while_running_says_what_to_do() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    drop(Database::open(&lock)?);
    fs::write(&path, [0xA5; 8192])?;
    let connection = Connection::open(&path)?;
    let error = connection
        .query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
            row.get::<_, i64>(0)
        })
        .map_err(StorageError::from)
        .err()
        .ok_or("the garbage was read as a database")?;
    let said = error.to_string();
    for wanted in ["is damaged", "`ren shutdown`", "`ren`", "kept"] {
        assert!(said.contains(wanted), "{wanted}: {said}");
    }
    let other = StorageError::from(rusqlite::Error::QueryReturnedNoRows).to_string();
    assert_eq!(other, "database error: Query returned no rows");
    Ok(())
}

fn damaged_in_the_write_log(path: &Path, lock: &DataDirLock) -> TestResult {
    let (mut database, _) = Database::open(lock)?;
    database
        .connection
        .execute_batch("CREATE TABLE zz (body); INSERT INTO zz VALUES (zeroblob(400000));")?;
    note(&mut database, "saved")?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = database.setup(Path::new("/w"), &model, true)?.id;
    let main = AgentName::try_from("main".to_owned())?;
    let task = TaskText::try_from("tidy up".to_owned())?;
    database.submit(workspace, &main, &task, RequestId::new(Uuid::from_u128(9)))?;
    backed_up(path)?;
    note(&mut database, "newer")?;
    database
        .connection
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
    database
        .connection
        .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    database.connection.execute_batch(
        "PRAGMA writable_schema = ON;
         UPDATE sqlite_schema SET rootpage = 1 WHERE name = 'zz';",
    )?;
    Ok(())
}

#[test]
fn a_crash_at_any_step_of_a_restore_ends_restored_or_still_damaged() -> TestResult {
    let program = std::env::current_exe()?;
    for step in 1..100 {
        let (temp, lock) = data()?;
        let path = lock.directory().database_path();
        damaged_in_the_write_log(&path, &lock)?;
        found(&path)?;
        drop(lock);
        let child = Command::new(&program)
            .args([
                "--exact",
                "--ignored",
                "storage::tests::backup::crashing_in_a_restore",
            ])
            .env("REN_CRASH_AT", format!("{step}:before"))
            .env("REN_CRASH_IN", path.parent().ok_or("no folder")?)
            .current_dir(temp.path())
            .output()?;
        let crashed = child.status.signal() == Some(6);
        assert!(crashed || child.status.success(), "{child:?}");
        let lock =
            DataDir::resolve(Some(path.parent().ok_or("no folder")?.into()), |_| None)?.lock()?;
        let database = match Database::open(&lock) {
            Ok((database, _)) => database,
            Err(error) => {
                assert!(error.is_damage(), "{step}: {error}");
                backup::restore(&lock, &found(&path)?)?.ok_or("nothing restored")?;
                Database::open(&lock)?.0
            }
        };
        assert!(holds(&database, "saved")?, "{step}");
        assert!(
            !holds(&database, "newer")?,
            "{step}: old data was opened silently"
        );
        assert!(
            database.agents_with_work()?.is_empty(),
            "{step}: a stopped task would start again"
        );
        let kept = names(&path, "damaged-")?;
        let live = fs::metadata(&path)?.ino();
        assert!(kept.iter().any(|name| name.ends_with(".db")), "{step}");
        for name in kept {
            assert_ne!(
                fs::metadata(path.with_file_name(name))?.ino(),
                live,
                "{step}"
            );
        }
        drop(temp);
        if !crashed {
            assert!(step > 4, "only {step} steps");
            return Ok(());
        }
    }
    Err("it never finished".into())
}

#[test]
#[ignore = "run by the crash test, which stops it part way"]
fn crashing_in_a_restore() -> TestResult {
    let Some(folder) = std::env::var_os("REN_CRASH_IN") else {
        return Ok(());
    };
    let lock = DataDir::resolve(Some(folder.into()), |_| None)?.lock()?;
    let path = lock.directory().database_path();
    backup::restore(&lock, &found(&path)?)?.ok_or("nothing restored")?;
    Ok(())
}

#[test]
fn damaged_copies_do_not_block_a_fresh_start() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    drop(Database::open(&lock)?);
    backed_up(&path)?;
    for name in names(&path, "backup-")? {
        ruin(&path.with_file_name(name))?;
    }
    ruin(&path)?;
    let damage = found(&path)?;
    assert_eq!(damage.copy, None);
    backup::restore(&lock, &damage)?.ok_or("nothing done")?;
    Database::open(&lock)?;
    Ok(())
}

#[test]
fn only_the_oldest_damaged_files_are_ever_removed() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    drop(Database::open(&lock)?);
    backed_up(&path)?;
    let mut kept = Vec::new();
    for round in 1..=5 {
        ruin(&path)?;
        let restored = backup::restore(&lock, &found(&path)?)?.ok_or("nothing done")?;
        kept.push(restored.damaged);
        let left: Vec<bool> = kept.iter().map(|file| file.exists()).collect();
        let expected: Vec<bool> = (1..=round).map(|at| at + 3 > round).collect();
        assert_eq!(left, expected, "round {round}");
    }
    Ok(())
}

#[test]
fn a_restore_that_cannot_write_changes_nothing() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    drop(Database::open(&lock)?);
    backed_up(&path)?;
    ruin(&path)?;
    let (damage, bytes) = (found(&path)?, fs::read(&path)?);
    let blocked = path.with_file_name("restoring.db");
    fs::create_dir_all(blocked.join("in-the-way"))?;
    assert!(backup::restore(&lock, &damage).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    assert!(names(&path, "damaged-")?.is_empty() && names(&path, "restored-")?.is_empty());
    fs::remove_dir_all(blocked)?;
    backup::restore(&lock, &damage)?.ok_or("nothing restored")?;
    Ok(())
}

#[test]
#[ignore = "needs TMPDIR on a filesystem of a few megabytes"]
fn a_restore_on_a_full_disk_changes_nothing() -> TestResult {
    let (temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (database, _) = Database::open(&lock)?;
    let copy = path.with_file_name("backup-1.db");
    database
        .connection
        .execute("VACUUM INTO ?1", [copy.to_str().ok_or("not text")?])?;
    drop(database);
    ruin(&path)?;
    let (damage, bytes) = (found(&path)?, fs::read(&path)?);
    let filler = temp.path().join("filler");
    let mut file = fs::File::create(&filler)?;
    while file.write_all(&[1; 4096]).is_ok() {}
    assert!(backup::restore(&lock, &damage).is_err());
    assert_eq!(fs::read(&path)?, bytes);
    assert!(names(&path, "damaged-")?.is_empty() && names(&path, "restored-")?.is_empty());
    drop(file);
    fs::remove_file(filler)?;
    backup::restore(&lock, &damage)?.ok_or("nothing restored")?;
    Ok(())
}
