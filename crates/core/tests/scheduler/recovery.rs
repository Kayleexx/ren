use super::*;

fn step(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn edit(old: &str, new: &str) -> serde_json::Value {
    step(
        "e",
        "edit_file",
        json!({ "path": "app.txt", "old": old, "new": new }),
    )
}

async fn ran(
    script: serde_json::Value,
    permission: Permission,
) -> TestResult<(Fixture, RunReport)> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(fixture.temp.path().join("work/app.txt"), "bad\n")?;
    let client = fixture.start().await?;
    client.permit("main", "edit_files", permission).await?;
    let run = client.submit("main", "make it good").await?;
    let report = client.finished(run).await?;
    Ok((fixture, report))
}

#[tokio::test]
async fn a_stuck_step_gets_a_fresh_start_and_the_work_goes_on() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Start again from the request", "seen": "editing app.txt",
          "reply": step("w", "create_file", json!({ "path": "new.txt", "content": "good\n" })) },
        { "role": "tool", "contains": "created new.txt", "reply": reply("made it") },
        { "role": "tool", "contains": "error", "reply": edit("missing", "good") },
        { "role": "user", "reply": edit("missing", "good") }
    ]);
    let (_fixture, report) = ran(script, Permission::Allow).await?;
    assert_eq!(report.run.status, RunState::Completed, "{report:?}");
    assert_eq!(report.run.result.as_deref(), Some("made it"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn what_stays_stuck_is_set_aside_named_and_not_written_over_your_files() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "Leave out what you are stuck on (editing app.txt)",
          "reply": step("w", "create_file", json!({ "path": "new.txt", "content": "good\n" })) },
        { "role": "tool", "contains": "created new.txt", "reply": reply("did the rest") },
        { "role": "user", "contains": "a different way", "reply": edit("missing", "good") },
        { "role": "tool", "contains": "error", "reply": edit("missing", "good") },
        { "role": "user", "reply": edit("missing", "good") }
    ]);
    let (fixture, report) = ran(script, Permission::Allow).await?;
    assert_eq!(report.run.status, RunState::Completed, "{report:?}");
    assert_eq!(report.run.missing, ["editing app.txt"], "{report:?}");
    assert_eq!(report.run.ending(), Some(Ending::Stuck), "{report:?}");
    assert_eq!(report.run.draft, Some(protocol::DraftState::Open));
    assert!(!fixture.temp.path().join("work/new.txt").exists());
    Ok(())
}

#[tokio::test]
async fn something_that_never_stops_failing_ends_after_a_few_fresh_starts() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "error", "reply": edit("missing", "good") },
        { "role": "user", "reply": edit("missing", "good") }
    ]);
    let (_fixture, report) = ran(script, Permission::Allow).await?;
    assert_eq!(report.run.status, RunState::Failed, "{report:?}");
    let why = report.run.error.unwrap_or_default();
    assert!(why.contains("still stuck editing app.txt after 2"), "{why}");
    Ok(())
}

#[tokio::test]
async fn failed_calls_to_rens_own_tools_never_count_against_the_job() -> TestResult {
    let bad = step("p", "progress", json!({ "updates": "nonsense" }));
    let write = step(
        "w",
        "create_file",
        json!({ "path": "new.txt", "content": "good\n" }),
    );
    let script = json!([
        { "role": "tool", "contains": "created new.txt", "reply": reply("made it") },
        { "role": "tool", "contains": "error", "times": 12, "reply": bad },
        { "role": "tool", "contains": "error", "reply": write },
        { "role": "user", "contains": "You got stuck", "reply": write },
        { "role": "user", "reply": bad }
    ]);
    let (_fixture, report) = ran(script, Permission::Allow).await?;
    assert_eq!(report.run.result.as_deref(), Some("made it"), "{report:?}");
    assert!(report.run.missing.is_empty(), "{report:?}");
    let calls = report.spent.model_calls;
    assert!(calls >= 14, "a fresh start cut the retries short: {calls}");
    Ok(())
}

#[tokio::test]
async fn calls_to_rens_own_tools_that_never_work_do_not_go_on_until_the_budget_is_gone()
-> TestResult {
    let bad = step("p", "progress", json!({ "updates": "nonsense" }));
    let script = json!([
        { "role": "tool", "contains": "error", "reply": bad },
        { "role": "user", "reply": bad }
    ]);
    let (_fixture, report) = ran(script, Permission::Allow).await?;
    assert_eq!(report.run.status, RunState::Failed, "{report:?}");
    let calls = report.spent.model_calls;
    assert!(calls < 120, "{calls} calls: {:?}", report.run.error);
    Ok(())
}

#[tokio::test]
async fn busy_work_that_passes_nothing_new_is_stopped_by_the_clock() -> TestResult {
    let mut script = vec![
        json!({ "role": "user", "contains": "Leave out what you are stuck on",
            "reply": reply("did the rest") }),
    ];
    script.extend((0..40).rev().map(|n| {
        let next = n + 1;
        let read = step("r", "read_file", json!({ "path": format!("f{next}.txt") }));
        json!({ "seen": format!("file number {n}."), "delay_ms": 100, "reply": read })
    }));
    let first = step("r", "read_file", json!({ "path": "f0.txt" }));
    script.push(json!({ "role": "user", "delay_ms": 100, "reply": first }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script.into())?;
    for n in 0..41 {
        let next = format!("file number {n}. now read f{}.txt\n", n + 1);
        std::fs::write(fixture.temp.path().join(format!("work/f{n}.txt")), next)?;
    }
    let client = fixture.start().await?;
    client
        .runtime
        .stuck_work_restarts_after(Duration::from_millis(700));
    let run = client.submit("main", "find the last file").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("did the rest"),
        "{report:?}"
    );
    assert!(
        report.spent.model_calls < 30,
        "{}",
        report.spent.model_calls
    );
    Ok(())
}

#[tokio::test]
async fn a_refused_permission_is_not_counted_as_a_failure() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "not allowed", "times": 5, "reply": edit("bad", "good") },
        { "role": "tool", "contains": "not allowed", "reply": reply("I may not change files") },
        { "role": "user", "reply": edit("bad", "good") }
    ]);
    let (_fixture, report) = ran(script, Permission::Deny).await?;
    let why = report.run.error.clone().unwrap_or_default();
    assert!(!why.contains("failing tool calls"), "{report:?}");
    Ok(())
}
