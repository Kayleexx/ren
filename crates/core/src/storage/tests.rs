use super::{migrate, *};
use crate::{
    clock::ManualClock,
    id::SequentialIds,
    paths::DataDir,
    state::{
        AgentState, AttemptState, InvocationState, OperationState, RunState, TaskState, WaitReason,
    },
};
use protocol::{EventCursor, EventKind, Timestamp};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn data() -> Result<(TempDir, DataDirLock), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let directory = DataDir::resolve(Some(temp.path().join("data")), |_| None)?;
    Ok((temp, directory.lock()?))
}

#[test]
fn first_run_initializes_and_reopen_is_current() -> TestResult {
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    assert_eq!(Database::inspect(&path)?, Inspection::Missing);

    let (database, migration) = Database::open(&lock)?;
    assert_eq!(migration, Migration::Initialized { to: SCHEMA_VERSION });
    assert_eq!(
        std::fs::metadata(&path)?.permissions().mode() & 0o777,
        0o600
    );
    let mode: String = database
        .connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    assert_eq!(mode, "wal");
    drop(database);

    assert_eq!(Database::inspect(&path)?, Inspection::Current);
    let (_, migration) = Database::open(&lock)?;
    assert_eq!(
        migration,
        Migration::Current {
            version: SCHEMA_VERSION
        }
    );
    Ok(())
}

#[test]
fn upgrade_keeps_data_and_a_failed_upgrade_changes_nothing() -> TestResult {
    let mut connection = Connection::open_in_memory()?;
    let first = "CREATE TABLE t (a INTEGER); INSERT INTO t VALUES (1);";
    migrate::apply(&mut connection, &[first])?;

    let broken = [first, "ALTER TABLE t ADD b INTEGER; SELECT * FROM missing;"];
    assert!(migrate::apply(&mut connection, &broken).is_err());
    assert!(connection.prepare("SELECT b FROM t").is_err());

    let upgraded = migrate::apply(&mut connection, &[first, "ALTER TABLE t ADD b INTEGER;"])?;
    assert_eq!(upgraded, Migration::Upgraded { from: 1, to: 2 });
    let a: i64 = connection.query_row("SELECT a FROM t", [], |row| row.get(0))?;
    assert_eq!(a, 1);
    Ok(())
}

#[test]
fn newer_and_foreign_databases_are_refused_untouched() -> TestResult {
    let cases = [
        (
            "PRAGMA application_id = 0x52454E31; PRAGMA user_version = 99;",
            true,
        ),
        ("CREATE TABLE someone_else (x);", false),
    ];
    for (setup, newer) in cases {
        let (_temp, lock) = data()?;
        let path = lock.directory().database_path();
        Connection::open(&path)?.execute_batch(setup)?;
        let before = std::fs::read(&path)?;

        let Err(error) = Database::open(&lock) else {
            return Err("opened an incompatible database".into());
        };
        assert_eq!(matches!(error, StorageError::TooNew { found: 99 }), newer);
        assert_eq!(matches!(error, StorageError::Foreign), !newer);
        assert_eq!(std::fs::read(&path)?, before);
    }
    Ok(())
}

#[test]
fn events_commit_with_their_change_and_cursors_are_never_reused() -> TestResult {
    let (_temp, lock) = data()?;
    let (mut database, _) = Database::open(&lock)?;
    let ids = SequentialIds::default();
    let clock = ManualClock::new(Timestamp(10));
    let append =
        |tx: &Transaction<'_>| Database::append_event(tx, &ids, &clock, EventKind::DaemonStarted);

    let rolled_back: Result<(), _> = database.write(|tx| {
        append(tx)?;
        Err(StorageError::Foreign)
    });
    assert!(rolled_back.is_err());
    assert!(database.events_after(EventCursor::START, 10)?.is_empty());

    let first = database.write(append)?;
    // Ordering follows the cursor even when the clock jumps backwards.
    clock.set(Timestamp(1));
    let second = database.write(append)?;
    let events = database.events_after(EventCursor::START, 10)?;
    assert_eq!(
        events.iter().map(|e| e.cursor).collect::<Vec<_>>(),
        [first, second]
    );
    assert_eq!(database.events_after(first, 10)?.len(), 1);

    database.write(|tx| Ok(tx.execute("DELETE FROM events", [])?))?;
    assert!(database.write(append)? > second);
    Ok(())
}

#[test]
fn schema_constraints_match_the_state_machines() -> TestResult {
    let (_temp, lock) = data()?;
    let (mut database, _) = Database::open(&lock)?;
    database.write(|tx| {
        tx.execute_batch(
            "INSERT INTO workspaces VALUES ('w', '/w', 0);
             INSERT INTO agents VALUES ('a', 'w', 'main', 'created', 0);
             INSERT INTO sessions VALUES ('s', 'a', 0);
             INSERT INTO runs VALUES ('r', 's', 'q', 'queued', 0);
             INSERT INTO tasks (id, run_id, status, created_at) VALUES ('t', 'r', 'ready', 0);
             INSERT INTO attempts VALUES ('p', 't', 1, 'running', 0);
             INSERT INTO model_invocations VALUES ('i', 'p', 'intent', '{}', NULL, 0);
             INSERT INTO tool_operations VALUES ('o', 't', 'hash', '{}', 'intent', NULL, 0);",
        )?;
        for state in AgentState::ALL {
            tx.execute("UPDATE agents SET status = ?1", [state.as_str()])?;
        }
        for state in RunState::ALL {
            tx.execute("UPDATE runs SET status = ?1", [state.as_str()])?;
        }
        for state in AttemptState::ALL {
            tx.execute("UPDATE attempts SET status = ?1", [state.as_str()])?;
        }
        for state in InvocationState::ALL {
            let response = (*state == InvocationState::Completed).then_some("{}");
            tx.execute(
                "UPDATE model_invocations SET status = ?1, response_json = ?2",
                (state.as_str(), response),
            )?;
        }
        for state in OperationState::ALL {
            tx.execute("UPDATE tool_operations SET status = ?1", [state.as_str()])?;
        }
        let waiting = WaitReason::ALL.iter().map(|r| TaskState::Waiting(*r));
        let others = [
            TaskState::Pending,
            TaskState::Ready,
            TaskState::Running,
            TaskState::Completed,
            TaskState::Failed,
            TaskState::Cancelled,
            TaskState::Superseded,
        ];
        for state in waiting.chain(others) {
            tx.execute(
                "UPDATE tasks SET status = ?1, wait_reason = ?2",
                (state.as_str(), state.wait_reason().map(WaitReason::as_str)),
            )?;
        }
        Ok(())
    })?;

    for invalid in [
        "UPDATE tasks SET status = 'waiting', wait_reason = NULL",
        "UPDATE runs SET status = 'done'",
        "INSERT INTO agents VALUES ('b', 'w', 'MAIN', 'ready', 0)",
        "INSERT INTO sessions VALUES ('x', 'nobody', 0)",
    ] {
        assert!(
            database.connection.execute(invalid, []).is_err(),
            "{invalid}"
        );
    }
    Ok(())
}
