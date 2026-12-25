use super::context::{call_model, correct, finish_with, outdated, start};
use super::memory::private;
use super::repair::workload;
use super::*;

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fingerprint(db: &Database) -> Outcome<Vec<String>> {
    let tables: Vec<String> = db
        .connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type = 'table'
             AND (name NOT LIKE 'sqlite_%' OR name = 'sqlite_sequence') ORDER BY name",
        )?
        .query_map([], |row| row.get(0))?
        .collect::<Result<_, _>>()?;
    let mut state = Vec::new();
    for table in tables {
        let columns: String = db.connection.query_row(
            "SELECT group_concat('quote(\"' || name || '\")', ' || ''|'' || ')
             FROM pragma_table_info(?1)",
            [&table],
            |row| row.get(0),
        )?;
        let rows: String = db.connection.query_row(
            &format!(
                "SELECT coalesce(group_concat(row, char(10)), '')
                 FROM (SELECT {columns} AS row FROM \"{table}\" ORDER BY row)"
            ),
            [],
            |row| row.get(0),
        )?;
        state.push(format!("{table}\n{rows}"));
    }
    Ok(state)
}

fn fail_on(db: &Database, operation: &str, table: &str, condition: &str) -> Outcome {
    db.connection.execute_batch(&format!(
        "CREATE TEMP TRIGGER fault BEFORE {operation} ON {table} WHEN {condition}
         BEGIN SELECT RAISE(ABORT, 'injected fault'); END"
    ))?;
    Ok(())
}

fn fail_on_event(db: &Database, kind: &str) -> Outcome {
    fail_on(
        db,
        "INSERT",
        "events",
        &format!("new.kind_json LIKE '%\"type\":\"{kind}\"%'"),
    )
}

fn heal(db: &Database) -> Outcome {
    db.connection.execute_batch("DROP TRIGGER fault")?;
    Ok(())
}

fn assistant_messages(db: &Database) -> Result<i64, rusqlite::Error> {
    count(
        db,
        "SELECT count(*) FROM session_messages WHERE role = 'assistant'",
    )
}

#[test]
fn a_submission_that_cannot_commit_leaves_nothing_and_retries_once() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_queued")?;
    assert!(
        db.submit(ws, &AgentName::main(), &task("q")?, request(1))
            .is_err()
    );
    assert_eq!(fingerprint(&db)?, before);
    heal(&db)?;
    let (run, _) = db.submit(ws, &AgentName::main(), &task("q")?, request(1))?;
    assert_eq!(
        db.submit(ws, &AgentName::main(), &task("q")?, request(1))?
            .0,
        run
    );
    assert_eq!(count(&db, "SELECT count(*) FROM runs")?, 1);
    Ok(())
}

#[test]
fn a_claim_that_cannot_commit_does_not_spend_or_skip_a_fencing_token() -> Outcome {
    let (_temp, _lock, mut db, ws, clock) = timed()?;
    let (run, _) = db.submit(ws, &AgentName::main(), &task("q")?, request(1))?;
    let fence = |db: &Database| count(db, "SELECT max(fencing_token) FROM tasks");

    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_started")?;
    assert!(db.claim(run).is_err());
    assert_eq!(fingerprint(&db)?, before);
    heal(&db)?;
    let first = db.claim(run)?.ok_or("not claimed")?;
    assert_eq!(fence(&db)?, 1);

    clock.set(Timestamp(10_000_000));
    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_recovered")?;
    assert!(db.claim(run).is_err());
    assert_eq!(fingerprint(&db)?, before);
    heal(&db)?;
    let second = db.claim(run)?.ok_or("not reclaimed")?;
    assert_eq!(fence(&db)?, 2);
    assert!(second.fence > first.fence);
    assert!(matches!(
        db.fail(&first, "late"),
        Err(StorageError::Superseded)
    ));
    Ok(())
}

#[test]
fn a_result_that_cannot_commit_is_not_accepted_and_commits_once_after() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (run, execution) = start(&mut db, ws, "q", 1)?;
    let (invocation, _) = call_model(&mut db, &execution)?;
    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_completed")?;
    assert!(finish_with(&mut db, &execution, invocation).is_err());
    assert_eq!(fingerprint(&db)?, before);
    assert_eq!(db.run(run)?.status, RunState::Running);
    heal(&db)?;
    assert_eq!(
        finish_with(&mut db, &execution, invocation)?,
        Committed::Accepted
    );
    assert!(finish_with(&mut db, &execution, invocation).is_err());
    assert_eq!(assistant_messages(&db)?, 1);
    assert_eq!(db.run(run)?.status, RunState::Completed);
    Ok(())
}

#[test]
fn a_helper_that_cannot_commit_leaves_the_parent_waiting_and_reports_once_after() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    another(&mut db, ws, "sora", 100).map_err(|e| e.to_string())?;
    let (parent, _) = db.ask_helper(
        ws,
        &AgentName::main(),
        &name("sora")?,
        &task("what is the limit")?,
        request(1),
    )?;
    let child = db.inspect_run(parent)?.children[0].id;
    let helper = db.claim(child)?.ok_or("helper not claimed")?;
    let (invocation, _) = call_model(&mut db, &helper)?;

    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_completed")?;
    assert!(finish_with(&mut db, &helper, invocation).is_err());
    assert_eq!(fingerprint(&db)?, before);
    assert_eq!(db.run(parent)?.status, RunState::Waiting);
    heal(&db)?;

    assert_eq!(
        finish_with(&mut db, &helper, invocation)?,
        Committed::Accepted
    );
    assert_eq!(db.run(parent)?.status, RunState::Completed);
    let said = db.conversation(ws, &AgentName::main())?;
    assert_eq!(said.iter().filter(|m| m.report.is_some()).count(), 1);
    assert_eq!(assistant_messages(&db)?, 2);
    Ok(())
}

#[test]
fn a_repair_that_cannot_commit_changes_nothing_and_is_recorded_once_after() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;
    let before = fingerprint(&db)?;
    fail_on_event(&db, "run_repaired")?;
    assert!(finish_with(&mut db, &w.resumed, w.synthesis).is_err());
    assert_eq!(fingerprint(&db)?, before);
    assert!(db.repairs(w.parent)?.is_empty());
    heal(&db)?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    assert_eq!(db.repairs(w.parent)?.len(), 1);
    Ok(())
}

#[test]
fn a_note_whose_annotation_cannot_commit_is_not_stored_at_all() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let note = private("graph: gateway=Gateway | uses | identity=Identity", "main")?;
    let before = fingerprint(&db)?;
    fail_on(&db, "INSERT", "knowledge_annotations", "1")?;
    assert!(db.remember(ws, &note, request(1)).is_err());
    assert_eq!(fingerprint(&db)?, before);
    heal(&db)?;
    let stored = db.remember(ws, &note, request(1))?;
    assert_eq!(db.remember(ws, &note, request(1))?.id, stored.id);
    assert_eq!(count(&db, "SELECT count(*) FROM memories")?, 1);
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_annotations")?, 1);
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_pending")?, 1);
    Ok(())
}

#[test]
fn a_rebuild_step_that_cannot_commit_keeps_its_cursor_and_finishes_without_duplicates() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    for n in 0..40_u128 {
        let line = format!("graph: n{n}=N{n} | uses | m{n}=M{n}");
        db.remember(ws, &private(&line, "main")?, request(n + 1))?;
    }
    while db.project_connections()? {}
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_edges")?, 40);

    db.rebuild_connections()?;
    assert!(db.project_connections()?);
    let cursor = count(&db, "SELECT seq FROM knowledge_rebuild")?;
    let before = fingerprint(&db)?;
    fail_on(&db, "UPDATE", "knowledge_rebuild", "1")?;
    assert!(db.project_connections().is_err());
    assert_eq!(fingerprint(&db)?, before);
    assert_eq!(count(&db, "SELECT seq FROM knowledge_rebuild")?, cursor);
    heal(&db)?;

    while db.project_connections()? {}
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_rebuild")?, 0);
    assert_eq!(count(&db, "SELECT count(*) FROM knowledge_edges")?, 40);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM (SELECT DISTINCT seq, position FROM knowledge_edges)"
        )?,
        40
    );
    Ok(())
}

fn reading(n: usize) -> ToolRequest {
    let arguments = serde_json::json!({ "path": format!("f{n}") });
    ToolRequest {
        call: ToolCall {
            id: format!("r{n}"),
            name: "read_file".to_owned(),
            arguments,
            origin: None,
            extra: None,
        },
        tool: Some("read_file"),
        effect: Effect::ReadOnly,
        refusal: None,
        edit: None,
        bypass: false,
    }
}

fn batch(db: &mut Database, run: RunId) -> Outcome<(Execution, InvocationId)> {
    let execution = db.claim(run)?.ok_or("not claimed")?;
    let invocation = call_model(db, &execution)?.0;
    let calls = (0..3).map(|n| reading(n).call).collect();
    let response = ModelResponse {
        content: String::new(),
        tool_calls: calls,
        finish_reason: FinishReason::ToolCalls,
        usage: crate::model::Usage::default(),
        model: None,
    };
    db.record_tool_turn(&execution, invocation, &response)?;
    Ok((execution, invocation))
}

fn results(db: &Database, execution: &Execution) -> Outcome<Vec<String>> {
    Ok(db
        .transcript(execution, usize::MAX)?
        .into_iter()
        .filter_map(|entry| entry.message.tool_call_id)
        .collect())
}

#[test]
fn a_batch_is_recorded_whole_and_each_result_survives_on_its_own() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    let (run, _) = db.submit(workspace, &AgentName::main(), &task("read")?, request(1))?;
    let (execution, invocation) = batch(&mut db, run)?;
    let requests = || (0..3).map(reading).collect::<Vec<_>>();

    let before = fingerprint(&db)?;
    fail_on(&db, "INSERT", "tool_operations", "new.call_id = 'r2'")?;
    assert!(db.admit(&execution, invocation, requests(), 4).is_err());
    assert_eq!(fingerprint(&db)?, before, "part of a batch was recorded");
    heal(&db)?;

    let gates = db.admit(&execution, invocation, requests(), 4)?;
    let [Gate::Run(first), Gate::Run(second), Gate::Run(third)] = gates[..] else {
        return Err(format!("{gates:?}").into());
    };
    db.finish_tool(&execution, third, "r2", true, "three")?;
    db.finish_tool(&execution, first, "r0", true, "one")?;
    drop(db);

    let (mut db, _) = Database::open(&lock)?;
    db.recover()?;
    let resumed = db.claim(run)?.ok_or("not claimed")?;
    assert_eq!(results(&db, &resumed)?, ["r0", "r2"]);
    let again = db.admit(&resumed, invocation, vec![reading(1)], 4)?;
    assert_eq!(
        again,
        [Gate::Run(second)],
        "the unfinished call kept its identity"
    );
    assert!(
        db.finish_tool(&execution, second, "r1", true, "late")
            .is_err(),
        "the old owner committed a result"
    );
    db.finish_tool(&resumed, second, "r1", true, "two")?;
    assert_eq!(results(&db, &resumed)?, ["r0", "r1", "r2"]);
    Ok(())
}

#[test]
fn a_result_arriving_after_cancellation_is_refused() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let (run, _) = db.submit(workspace, &AgentName::main(), &task("read")?, request(1))?;
    let (execution, invocation) = batch(&mut db, run)?;
    let gates = db.admit(&execution, invocation, vec![reading(0)], 4)?;
    let [Gate::Run(operation)] = gates[..] else {
        return Err(format!("{gates:?}").into());
    };
    db.cancel(run)?;
    let before = fingerprint(&db)?;
    assert!(
        db.finish_tool(&execution, operation, "r0", true, "late")
            .is_err()
    );
    assert_eq!(fingerprint(&db)?, before);
    Ok(())
}
