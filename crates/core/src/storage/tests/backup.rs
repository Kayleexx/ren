use super::*;
use crate::storage::backup::{self, Damage};
use std::{fs, io::Write as _, os::unix::fs::FileExt};

fn backed_up(database: &mut Database, path: &Path) -> Result<bool, StorageError> {
    let erasures = database.erasures();
    let taken = backup::take(path)?;
    database.keep_backup(&taken, erasures)
}

fn note(database: &mut Database, key: &str) -> Result<(), StorageError> {
    database.write(|tx| {
        tx.execute("INSERT INTO revisions VALUES (?1, 7)", [key])?;
        Ok(())
    })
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
    assert!(backed_up(&mut database, &path)?);
    note(&mut database, "second")?;
    assert!(backed_up(&mut database, &path)?);
    note(&mut database, "third")?;
    assert!(backed_up(&mut database, &path)?);
    drop(database);
    assert_eq!(backup::damage(&path), None);

    let kept = names(&path, "backup-")?;
    ruin(&path.with_file_name(&kept[2]))?;
    ruin(&path)?;
    let error = Database::open(&lock).err().ok_or("opened a damaged file")?;
    assert!(error.is_damage(), "{error}");
    fs::write(path.with_file_name("ren.db-wal"), "left by the old one")?;

    let damage = found(&path)?;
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
        backed_up(&mut database, &path)?;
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
fn a_few_backups_are_kept_and_taken_once_a_day() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    assert!(backup::wait(&path).is_zero());
    let mut seen = Vec::new();
    for _ in 0..5 {
        backed_up(&mut database, &path)?;
        seen.extend(names(&path, "backup-")?.pop());
    }
    assert_eq!(names(&path, "backup-")?, seen[2..]);
    assert_eq!(
        crate::storage::copies(&path).len(),
        3,
        "forgetting reaches them"
    );
    assert!(backup::wait(&path) > Duration::from_secs(23 * 60 * 60));
    let mode = fs::metadata(path.with_file_name(&seen[4]))?.permissions();
    assert_eq!(mode.mode() & 0o777, 0o600);
    Ok(())
}

#[test]
fn a_backup_made_while_something_was_deleted_is_thrown_away() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let (mut database, _) = Database::open(&lock)?;
    let erasures = database.erasures();
    let taken = backup::take(&path)?;
    database.scrub(|_| Ok(()))?;
    assert!(!database.keep_backup(&taken, erasures)?);
    assert!(!taken.exists() && names(&path, "backup-")?.is_empty());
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
    backed_up(&mut database, &path)?;
    drop(database);
    ruin(&path)?;
    let restored = backup::restore(&lock, &found(&path)?)?.ok_or("nothing restored")?;
    assert_eq!(restored.stopped, 1);
    let (database, _) = Database::open(&lock)?;
    assert_eq!(database.run(run)?.status, RunState::Cancelled);
    assert!(database.agents_with_work()?.is_empty());
    Ok(())
}
