mod backup;
mod claims;
mod context;
mod delete;
mod dream;
mod edits;
mod faults;
mod graph;
mod graph_bench;
mod memory;
mod recall_bench;
mod repair;
mod replies;
mod reports;
mod sessions;

use super::{migrate, notice, *};
use crate::{
    clock::{Clock, ManualClock},
    id::SequentialIds,
    model::{FinishReason, ModelResponse, ToolCall, Usage as TokenUsage},
    paths::DataDir,
    tool::{Effect, Tool},
};
use protocol::{
    ActivityKind, AgentName, ApprovalKind, Decision, EventCursor, EventKind, InvocationId,
    ModelSettings, OperationId, Permission, Purpose, RequestId, Role, RunId, TaskText, Timestamp,
    WorkspaceId,
    state::{
        AgentState, AttemptState, InvocationState, OperationState, RunState, TaskState, WaitReason,
    },
};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tempfile::TempDir;
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[derive(Debug)]
struct Shared(Arc<ManualClock>);

impl Clock for Shared {
    fn now(&self) -> Timestamp {
        self.0.now()
    }
}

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
fn an_upgrade_keeps_a_private_copy_until_something_is_forgotten() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let mut older = Connection::open(&path)?;
    migrate::apply(
        &mut older,
        &migrate::MIGRATIONS[..SCHEMA_VERSION as usize - 1],
    )?;
    older.execute_batch("INSERT INTO revisions VALUES ('kept', 7);")?;
    drop(older);
    let earlier = path.with_file_name("before-schema-2-was-1.db");
    let partial = path.with_file_name("before-schema-unfinished");
    std::fs::write(&earlier, "from an earlier upgrade")?;
    std::fs::write(&partial, "left by a killed upgrade")?;

    let (database, migration) = Database::open(&lock)?;
    let from = SCHEMA_VERSION - 1;
    assert_eq!(
        migration,
        Migration::Upgraded {
            from,
            to: SCHEMA_VERSION
        }
    );
    let mut kept = super::copies(&path);
    kept.sort();
    assert_eq!(kept.len(), 2);
    assert!(kept.contains(&earlier) && !partial.exists());
    kept.retain(|copy| *copy != earlier);
    assert_eq!(
        std::fs::metadata(&kept[0])?.permissions().mode() & 0o777,
        0o600
    );
    let copy = Connection::open(&kept[0])?;
    let version: u32 = copy.pragma_query_value(None, "user_version", |row| row.get(0))?;
    let row: i64 = copy.query_row(
        "SELECT revision FROM revisions WHERE key = 'kept'",
        [],
        |r| r.get(0),
    )?;
    assert_eq!((version, row), (from, 7));
    drop(database);

    let (_, migration) = Database::open(&lock)?;
    assert_eq!(
        migration,
        Migration::Current {
            version: SCHEMA_VERSION
        }
    );
    kept.push(earlier);
    kept.sort();
    let mut now = super::copies(&path);
    now.sort();
    assert_eq!(now, kept, "opening again leaves them alone");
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
    let clock = Arc::new(ManualClock::new(Timestamp(10)));
    let (mut database, _) = Database::open_with(
        &lock,
        Box::new(SequentialIds::default()),
        Box::new(Shared(Arc::clone(&clock))),
    )?;
    let append = |tx: &Tx<'_>| tx.event(EventKind::DaemonStarted);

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
            "INSERT INTO workspaces (id, root, created_at) VALUES ('w', '/w', 0);
             INSERT INTO agents (id, workspace_id, name, status, created_at)
                 VALUES ('a', 'w', 'main', 'created', 0);
             INSERT INTO sessions (id, agent_id, created_at) VALUES ('s', 'a', 0);
             INSERT INTO runs (id, session_id, request_id, status, created_at)
                 VALUES ('r', 's', 'q', 'queued', 0);
             INSERT INTO tasks (id, run_id, status, created_at) VALUES ('t', 'r', 'ready', 0);
             INSERT INTO attempts (id, task_id, fencing_token, status, started_at) VALUES ('p', 't', 1, 'running', 0);
             INSERT INTO model_invocations VALUES ('i', 'p', 'intent', '{}', NULL, 0, 0, 0);
             INSERT INTO tool_operations (id, task_id, tool, arguments_json, status, created_at)
                 VALUES ('o', 't', 'hash', '{}', 'intent', 0);",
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
        "INSERT INTO agents (id, workspace_id, name, status, created_at)
         VALUES ('b', 'w', 'MAIN', 'ready', 0)",
        "INSERT INTO sessions VALUES ('x', 'nobody', 0)",
    ] {
        assert!(
            database.connection.execute(invalid, []).is_err(),
            "{invalid}"
        );
    }
    Ok(())
}

fn request(n: u128) -> RequestId {
    RequestId::new(Uuid::from_u128(n))
}

fn name(text: &str) -> Result<AgentName, &'static str> {
    AgentName::try_from(text.to_owned())
}

fn task(text: &str) -> Result<TaskText, &'static str> {
    TaskText::try_from(text.to_owned())
}

fn configured() -> Result<(TempDir, DataDirLock, Database, WorkspaceId), Box<dyn std::error::Error>>
{
    let (temp, lock) = data()?;
    let (mut database, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = database.setup(temp.path(), &model, false)?.id;
    Ok((temp, lock, database, workspace))
}

fn answer(text: &str, tool_calls: Vec<ToolCall>) -> ModelResponse {
    ModelResponse {
        content: text.into(),
        tool_calls,
        finish_reason: FinishReason::Stop,
        usage: TokenUsage::default(),
        model: None,
    }
}

/// Records a model call, without a request to speak of.
fn begin(
    database: &mut Database,
    execution: &Execution,
) -> Result<Option<InvocationId>, StorageError> {
    let begun = database.begin_invocation(execution, usize::MAX, |_| {
        Ok(((), "{}".to_owned(), Vec::new(), Vec::new()))
    })?;
    Ok(match begun {
        Begin::Ready(id, ()) => Some(id),
        Begin::Ended | Begin::Repaired | Begin::Stopped(_) => None,
    })
}

fn count(database: &Database, sql: &str) -> Result<i64, rusqlite::Error> {
    database.connection.query_row(sql, [], |row| row.get(0))
}

#[test]
fn repeated_setup_keeps_one_main_and_versions_model_changes() -> TestResult {
    let (temp, _lock, mut database, workspace) = configured()?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    assert_eq!(database.setup(temp.path(), &model, false)?.id, workspace);
    let changed = ModelSettings::Mock {
        script: "/t".into(),
    };
    let view = database.setup(temp.path(), &changed, false)?;
    assert!(view.is_default && view.model == changed);
    assert_eq!(count(&database, "SELECT count(*) FROM agents")?, 1);
    assert_eq!(
        count(&database, "SELECT count(*) FROM workspace_models")?,
        2
    );
    Ok(())
}

#[test]
fn resolution_prefers_the_nearest_registered_ancestor() -> TestResult {
    let (temp, _lock, mut database, outer) = configured()?;
    let nested = temp.path().join("nested");
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let inner = database.setup(&nested, &model, false)?.id;
    assert_eq!(database.resolve(&nested.join("deep"))?.id, inner);
    assert_eq!(database.resolve(&temp.path().join("other"))?.id, outer);
    Ok(())
}

#[test]
fn a_folder_that_was_never_set_up_does_not_use_another_project() -> TestResult {
    let (temp, _lock, database, outer) = configured()?;
    let refused = database.resolve(Path::new("/nowhere"));
    assert!(refused.is_err_and(|error| error.to_string().contains("/nowhere")));

    let (clone, inside) = (temp.path().join("clone"), temp.path().join("clone/src"));
    std::fs::create_dir_all(&inside)?;
    std::fs::write(clone.join(".git"), "gitdir: /x/.git/worktrees/clone")?;
    assert_eq!(database.resolve(&inside)?.id, outer);
    std::fs::create_dir(temp.path().join(".git"))?;
    for folder in [&clone, &inside] {
        assert!(database.resolve(folder).is_err(), "{folder:?}");
    }
    std::fs::write(clone.join(".git"), "gitdir: ../.git/modules/clone")?;
    assert_eq!(database.resolve(&inside)?.id, outer);
    assert_eq!(database.default_workspace()?.id, outer);
    Ok(())
}

#[test]
fn a_large_team_with_long_purposes_still_fits_one_reply() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let purpose = Purpose::try_from("é".repeat(protocol::MAX_PURPOSE_CHARS))?;
    for n in 0..700 {
        let agent = name(&format!("agent{n}"))?;
        database.create_agent(workspace, &agent, &purpose, request(n + 1))?;
    }
    let listed = database.list_agents(workspace)?;
    assert_eq!(listed.len(), 701);
    assert!(serde_json::to_string(&listed)?.len() < protocol::MAX_FRAME_BYTES);
    assert!(listed[1].purpose.ends_with('…'));
    let one = database.agent(workspace, &name("agent0")?)?;
    assert_eq!(one.purpose.chars().count(), protocol::MAX_PURPOSE_CHARS);
    Ok(())
}

#[test]
fn agent_names_are_unique_reserved_and_idempotent() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let purpose = Purpose::try_from("research".to_owned())?;
    let sora = database.create_agent(workspace, &name("sora")?, &purpose, request(1))?;
    let again = database.create_agent(workspace, &name("sora")?, &purpose, request(1))?;
    assert_eq!(sora.id, again.id);
    for taken in ["SORA", "Main"] {
        let result = database.create_agent(workspace, &name(taken)?, &purpose, request(2));
        assert!(result.is_err(), "{taken}");
    }
    assert!(database.agent(workspace, &name("nobody")?).is_err());
    assert_eq!(database.list_agents(workspace)?.len(), 2);
    Ok(())
}

#[test]
fn a_message_moved_up_says_so_while_it_waits() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let (run, _) = database.submit(workspace, &AgentName::main(), &task("hi")?, request(1))?;
    assert_eq!(database.run(run)?.waiting, None);
    database.hurry_queued(run)?;
    assert_eq!(database.run(run)?.waiting, None, "nothing to move ahead of");
    let (busy, _) = database.submit(workspace, &AgentName::main(), &task("x")?, request(2))?;
    database.connection.execute(
        "UPDATE runs SET status = 'running' WHERE id = ?1",
        [busy.to_string()],
    )?;
    let shown = database.run(run)?.waiting;
    assert_eq!(shown.as_deref(), Some("queued, moved up"));
    Ok(())
}

#[test]
fn duplicate_submission_is_one_run_and_the_queue_is_bounded() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    let (first, _) = database.submit(workspace, &main, &task("hi")?, request(1))?;
    let (again, _) = database.submit(workspace, &main, &task("hi")?, request(1))?;
    assert_eq!(first, again);
    assert!(
        database
            .submit(workspace, &main, &task("other")?, request(1))
            .is_err()
    );
    for n in 2..=u128::from(MAX_PENDING_RUNS) {
        database.submit(workspace, &main, &task("x")?, request(n))?;
    }
    let full = database.submit(workspace, &main, &task("x")?, request(999));
    assert!(matches!(full, Err(StorageError::Rejected { .. })));
    assert_eq!(count(&database, "SELECT count(*) FROM runs")?, 32);
    Ok(())
}

#[test]
fn recovery_keeps_recorded_steps_and_rejects_the_old_attempt() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let (run, agent) = database.submit(workspace, &AgentName::main(), &task("q")?, request(1))?;
    let old = database.claim(run)?.ok_or("not started")?;
    let call = ToolCall {
        id: "c".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({"path": "a"}),
        origin: None,
        extra: None,
    };
    let invocation = begin(&mut database, &old)?.ok_or("revoked")?;
    database.record_tool_turn(&old, invocation, &answer("", vec![call.clone()]))?;
    let operation = database.begin_tool(&old, invocation, &call, Effect::ReadOnly)?;
    database.finish_tool(&old, operation.id, "c", true, "contents")?;
    let interrupted = begin(&mut database, &old)?.ok_or("revoked")?;

    // The daemon dies here; a new one takes over.
    assert_eq!(database.recover()?, [agent]);
    let new = database.claim(run)?.ok_or("not recovered")?;
    assert!(matches!(
        database.complete(&old, interrupted, &answer("late", Vec::new())),
        Err(StorageError::Superseded)
    ));
    let roles: Vec<Role> = database
        .transcript(&new, usize::MAX)?
        .iter()
        .map(|e| e.message.role)
        .collect();
    assert_eq!(roles, [Role::User, Role::Assistant, Role::Tool]);

    let second = begin(&mut database, &new)?.ok_or("revoked")?;
    database.complete(&new, second, &answer("done", Vec::new()))?;
    let view = database.run(run)?;
    assert_eq!(
        (view.status, view.result.as_deref()),
        (RunState::Completed, Some("done"))
    );
    assert_eq!(count(&database, "SELECT count(*) FROM tool_operations")?, 1);
    assert!(database.claim(run)?.is_none());
    Ok(())
}

#[test]
fn cancellation_wins_over_a_later_completion_and_history_excludes_it() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    let (run, _) = database.submit(workspace, &main, &task("first")?, request(1))?;
    let execution = database.claim(run)?.ok_or("not started")?;
    let invocation = begin(&mut database, &execution)?.ok_or("revoked")?;
    assert_eq!(database.cancel(run)?.status, RunState::Cancelled);
    assert!(matches!(
        database.complete(&execution, invocation, &answer("late", Vec::new())),
        Err(StorageError::Superseded)
    ));
    assert_eq!(database.cancel(run)?.status, RunState::Cancelled);

    let (next, _) = database.submit(workspace, &main, &task("second")?, request(2))?;
    let execution = database.claim(next)?.ok_or("not started")?;
    let texts: Vec<String> = database
        .transcript(&execution, usize::MAX)?
        .into_iter()
        .map(|e| e.message.content)
        .collect();
    assert_eq!(texts, ["second"]);
    assert_eq!(database.conversation(workspace, &main)?.len(), 2);

    database.new_session(workspace, &main)?;
    assert!(database.conversation(workspace, &main)?.is_empty());
    Ok(())
}

#[test]
fn repeated_crashes_eventually_fail_the_run() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let (run, _) = database.submit(workspace, &AgentName::main(), &task("q")?, request(1))?;
    let mut starts = 0;
    while database.claim(run)?.is_some() {
        database.recover()?;
        starts += 1;
        assert!(starts < 20, "unbounded recovery");
    }
    assert_eq!(database.run(run)?.status, RunState::Failed);
    Ok(())
}

#[test]
fn history_loading_is_bounded_and_unfinished_work_is_indexed() -> TestResult {
    let (_temp, _lock, mut database, workspace) = configured()?;
    let main = AgentName::main();
    for n in 1..=20 {
        let (run, _) = database.submit(workspace, &main, &task(&"q".repeat(100))?, request(n))?;
        let execution = database.claim(run)?.ok_or("not started")?;
        let invocation = begin(&mut database, &execution)?.ok_or("revoked")?;
        database.complete(
            &execution,
            invocation,
            &answer(&"a".repeat(100), Vec::new()),
        )?;
    }
    let (run, agent) = database.submit(workspace, &main, &task("now")?, request(99))?;
    let execution = database.claim(run)?.ok_or("not started")?;
    let loaded = database.transcript(&execution, 500)?;
    // Whole runs only, newest last, and far fewer than the session holds.
    assert_eq!(loaded.len(), 7, "{loaded:?}");
    assert_eq!(loaded.last().map(|e| e.run), Some(run));
    assert_eq!(database.transcript(&execution, 0)?.len(), 1);

    let plan: String = database.connection.query_row(
        "EXPLAIN QUERY PLAN SELECT r.id FROM runs r JOIN sessions s ON s.id = r.session_id
         WHERE s.agent_id = ?1 AND r.status IN ('queued', 'running')",
        [agent.to_string()],
        |row| row.get(3),
    )?;
    assert!(
        plan.contains("USING") && !plan.starts_with("SCAN r"),
        "{plan}"
    );

    let listing = format!(
        "EXPLAIN QUERY PLAN {} WHERE a.workspace_id = ?1 ORDER BY r.rowid DESC LIMIT 1",
        runs::SELECT_RUN
    );
    let mut statement = database.connection.prepare(&listing)?;
    let steps = statement
        .query_map([workspace.to_string()], |row| row.get::<_, String>(3))?
        .collect::<Result<Vec<_>, _>>()?;
    assert!(
        !steps.iter().any(|step| step.contains("TEMP B-TREE")),
        "{steps:?}"
    );
    Ok(())
}

#[test]
fn watchers_hear_only_committed_events() -> TestResult {
    let (_temp, lock) = data()?;
    let (mut database, _) = Database::open(&lock)?;
    let changes = database.changes();
    let rolled_back: Result<(), _> = database.write(|tx| {
        tx.event(EventKind::DaemonStarted)?;
        Err(StorageError::Foreign)
    });
    assert!(rolled_back.is_err() && !changes.has_changed()?);
    let cursor = database.write(|tx| tx.event(EventKind::DaemonStarted))?;
    assert_eq!(*changes.borrow(), cursor);
    Ok(())
}

type Timed = (
    TempDir,
    DataDirLock,
    Database,
    WorkspaceId,
    Arc<ManualClock>,
);

/// A configured database whose clock the test moves.
fn timed() -> Result<Timed, Box<dyn std::error::Error>> {
    let (temp, lock) = data()?;
    let clock = Arc::new(ManualClock::new(Timestamp(1_000)));
    let (mut database, _) = Database::open_with(
        &lock,
        Box::new(SequentialIds::default()),
        Box::new(Shared(Arc::clone(&clock))),
    )?;
    let script = ModelSettings::Mock {
        script: temp.path().join("mock.json"),
    };
    let workspace = database.setup(temp.path(), &script, true)?.id;
    Ok((temp, lock, database, workspace, clock))
}

fn call(name: &str, arguments: serde_json::Value) -> ToolCall {
    ToolCall {
        id: format!("call-{name}"),
        name: name.into(),
        arguments,
        origin: None,
        extra: None,
    }
}

/// Claims the run and records a model turn asking for `calls`.
fn turn(
    database: &mut Database,
    run: RunId,
    calls: &[(&ToolCall, Effect)],
) -> Result<(Execution, Vec<OperationId>), Box<dyn std::error::Error>> {
    let execution = database.claim(run)?.ok_or("not claimed")?;
    let invocation = begin(database, &execution)?.ok_or("revoked")?;
    let asked = calls.iter().map(|(c, _)| (*c).clone()).collect();
    database.record_tool_turn(&execution, invocation, &answer("", asked))?;
    let mut operations = Vec::new();
    for (call, effect) in calls {
        operations.push(
            database
                .begin_tool(&execution, invocation, call, *effect)?
                .id,
        );
    }
    Ok((execution, operations))
}

fn finish_run(database: &mut Database, run: RunId, text: &str) -> TestResult {
    let execution = database.claim(run)?.ok_or("not claimed")?;
    let invocation = begin(database, &execution)?.ok_or("revoked")?;
    database.complete(&execution, invocation, &answer(text, Vec::new()))?;
    Ok(())
}

fn another(database: &mut Database, workspace: WorkspaceId, who: &str, id: u128) -> TestResult {
    let purpose = Purpose::try_from("helps".to_owned())?;
    database.create_agent(workspace, &name(who)?, &purpose, request(id))?;
    Ok(())
}

fn to_helper(agent: &str, task: &str) -> crate::tool::Delegation {
    crate::tool::Delegation {
        agent: agent.to_owned(),
        task: task.to_owned(),
        requirements: Vec::new(),
    }
}

#[test]
fn building_a_prompt_costs_the_same_however_much_has_been_folded_away() -> TestResult {
    let cost = |folded: u32| -> Result<u64, Box<dyn std::error::Error>> {
        let (_temp, _lock, mut database, workspace) = configured()?;
        let (run, _) = database.submit(workspace, &AgentName::main(), &task("q")?, request(1))?;
        let execution = database.claim(run)?.ok_or("not started")?;
        let add = |count: u32, state: u8| {
            database.connection.execute(
                "WITH RECURSIVE n (i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < ?1)
                 INSERT INTO session_messages (session_id, run_id, seq, role, content, folded, created_at)
                 SELECT ?2, ?3, (SELECT max(seq) FROM session_messages) + i, 'assistant', 'step', ?4, 0
                 FROM n",
                rusqlite::params![count, execution.session.to_string(), run.to_string(), state],
            )
        };
        add(folded, 2)?;
        add(20, 0)?;
        let steps = Arc::new(AtomicU64::new(0));
        let counted = Arc::clone(&steps);
        database.connection.progress_handler(
            1,
            Some(move || {
                counted.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )?;
        assert_eq!(database.transcript(&execution, usize::MAX)?.len(), 21);
        Ok(steps.load(Ordering::Relaxed))
    };
    let (short, long) = (cost(100)?, cost(5000)?);
    assert!(long < short + short / 5, "{short} steps, then {long}");
    Ok(())
}

#[test]
fn web_search_is_listed_only_once_a_service_is_set() -> TestResult {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let listed = |db: &Database| -> Result<bool, Box<dyn std::error::Error>> {
        let rules = db.permissions(workspace, &name("main")?)?;
        Ok(rules.iter().any(|rule| rule.tool == "web_search"))
    };
    assert!(!listed(&db)?);
    db.set_web_search_service(Some("https://search.example/"))?;
    assert!(listed(&db)?);
    Ok(())
}

#[test]
fn an_open_draft_from_the_main_branch_keeps_its_files_but_not_its_pass() -> TestResult {
    const MAIN: usize = 28;
    let (_temp, lock) = data()?;
    let path = lock.directory().database_path();
    let mut old = Connection::open(&path)?;
    migrate::apply(&mut old, &migrate::MIGRATIONS[..MAIN])?;
    old.execute_batch(
        "INSERT INTO workspaces (id, root, created_at) VALUES ('w', '/w', 0);
         INSERT INTO agents (id, workspace_id, name, status, created_at)
             VALUES ('a', 'w', 'main', 'ready', 7);
         INSERT INTO sessions (id, agent_id, created_at) VALUES ('s', 'a', 7);
         INSERT INTO drafts (id, session_id, root, state) VALUES ('open', 's', '/w', 'open');
         INSERT INTO drafts (id, session_id, root, state) VALUES ('done', 's', '/w', 'applied');
         INSERT INTO draft_files (draft_id, path, base, content)
             VALUES ('open', 'app.txt', x'6f6e65', x'4f4e45');
         INSERT INTO test_commands VALUES ('w', 'cargo test');",
    )?;
    drop(old);

    let (database, migration) = Database::open(&lock)?;
    assert_eq!(
        migration,
        Migration::Upgraded {
            from: MAIN as u32,
            to: SCHEMA_VERSION
        }
    );
    let files = database.draft_files("open")?;
    assert_eq!(files[0].content.as_deref(), Some(&b"ONE"[..]));
    let hash = |id: &str| -> Result<Option<String>, rusqlite::Error> {
        database
            .connection
            .query_row("SELECT hash FROM drafts WHERE id = ?1", [id], |row| {
                row.get(0)
            })
    };
    assert_eq!(hash("open")?.as_deref(), Some(""));
    assert_eq!(hash("done")?, None);
    let command: String = database.connection.query_row(
        "SELECT command FROM test_commands WHERE workspace_id = 'w'",
        [],
        |row| row.get(0),
    )?;
    assert_eq!(command, "cargo test");
    Ok(())
}

#[test]
fn what_a_chat_has_read_is_found_without_scanning_every_task() -> TestResult {
    let (_temp, lock) = data()?;
    let (database, _) = Database::open(&lock)?;
    let mut statement = database
        .connection
        .prepare(&format!("EXPLAIN QUERY PLAN {}", super::origin::SEEN))?;
    let steps = statement
        .query_map(["run", "mask", "unrun"], |row| row.get::<_, String>(3))?
        .collect::<Result<Vec<_>, _>>()?;
    let whole: Vec<&String> = steps
        .iter()
        .filter(|step| {
            ["SCAN o", "SCAN r", "SCAN d", "SCAN k", "SCAN g"]
                .iter()
                .any(|table| step.as_str() == *table || step.starts_with(&format!("{table} ")))
        })
        .collect();
    assert!(whole.is_empty(), "{steps:#?}");
    Ok(())
}
