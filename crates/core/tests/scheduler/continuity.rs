use super::*;

async fn answer(client: &Client, agent: &str, text: &str) -> TestResult<String> {
    let run = client.submit(agent, text).await?;
    let report = client.finished(run).await?;
    Ok(report.run.result.or(report.run.error).unwrap_or_default())
}

async fn after_a_failed_read() -> TestResult<(Fixture, Client)> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), reading_then_failing())?;
    let client = fixture.start().await?;
    assert_eq!(answer(&client, "main", "read the note").await?, "boom");
    Ok((fixture, client))
}

#[tokio::test]
async fn only_an_explicit_request_continues_unfinished_work() -> TestResult {
    let (_fixture, client) = after_a_failed_read().await?;
    client.agent("sora").await?;
    assert_eq!(answer(&client, "sora", "continue").await?, "saw nothing");
    assert_eq!(answer(&client, "main", "continue").await?, "saw heliotrope");
    assert_eq!(answer(&client, "main", "continue").await?, "saw heliotrope");
    let (_fixture, client) = after_a_failed_read().await?;
    assert_eq!(answer(&client, "main", "hello").await?, "saw nothing");
    assert_eq!(answer(&client, "main", "continue").await?, "saw nothing");
    Ok(())
}

#[tokio::test]
async fn continuing_reads_again_and_respects_permissions() -> TestResult {
    let (fixture, client) = after_a_failed_read().await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "continue").await?, "saw violet");
    let (_fixture, client) = after_a_failed_read().await?;
    client.permit("main", "read_file", Permission::Deny).await?;
    assert_eq!(answer(&client, "main", "continue").await?, "saw nothing");
    Ok(())
}

#[tokio::test]
async fn earlier_answers_are_marked_outdated_or_withheld() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "seen": "heliotrope", "reply": reply("saw heliotrope") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    assert_eq!(
        answer(&client, "main", "and the note?").await?,
        "saw heliotrope"
    );
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "the note again?").await?, "flagged");

    let script = json!([
        { "role": "user", "seen": "heliotrope", "reply": reply("saw heliotrope") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    client.permit("main", "read_file", Permission::Deny).await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw nothing"
    );
    client.new_conversation("main").await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw nothing"
    );
    client
        .permit("main", "read_file", Permission::Allow)
        .await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw heliotrope"
    );
    Ok(())
}

#[tokio::test]
async fn a_stopped_task_and_its_helpers_report_can_be_continued() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "the user stopped it", "contains": "reported: cobalt",
          "reply": reply("has the report") },
        { "role": "user", "contains": "ask sora", "times": 1,
          "reply": calls("delegate", json!({ "agent": "sora", "task": "name a metal" })) },
        { "role": "user", "contains": "name a metal", "reply": reply("cobalt") },
        { "role": "tool", "delay_ms": 60000, "reply": reply("never") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.submit("main", "ask sora").await?;
    client
        .until(run, |r| {
            r.children.iter().any(|c| c.status == RunState::Completed)
                && r.run.status == RunState::Running
        })
        .await?;
    client.call(Request::Cancel { run }).await?;
    client.finished(run).await?;
    assert_eq!(answer(&client, "main", "continue").await?, "has the report");
    Ok(())
}

#[tokio::test]
async fn a_reply_full_of_bad_calls_still_reaches_the_model() -> TestResult {
    let bad: Vec<_> = (0..8)
        .map(|n| {
            json!({ "id": format!("c{n}"), "name": "read_file",
            "arguments": { "path": format!("missing{n}") } })
        })
        .collect();
    let script = json!([
        { "role": "user", "reply": { "response":
            { "finish_reason": "tool_calls", "tool_calls": bad } } },
        { "role": "tool", "reply": reply("recovered") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    assert_eq!(answer(&client, "main", "go").await?, "recovered");
    Ok(())
}

#[tokio::test]
async fn a_task_needing_far_more_than_twenty_turns_runs_to_its_end() -> TestResult {
    let turns = 30;
    let mut rules =
        vec![json!({ "role": "user", "reply": calls("read_file", json!({ "path": "f0.txt" })) })];
    for k in 0..turns {
        let next = if k + 1 == turns {
            reply("read them all")
        } else {
            calls("read_file", json!({ "path": format!("f{}.txt", k + 1) }))
        };
        rules.insert(
            0,
            json!({ "role": "tool", "contains": format!("page {k}."), "reply": next }),
        );
    }
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    for k in 0..turns {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    let run = client.submit("main", "read every page").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("read them all"));
    Ok(())
}

#[tokio::test]
async fn turns_that_learn_nothing_new_stop_the_task_with_a_reason() -> TestResult {
    let script = json!([
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 5 })) },
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 6 })) },
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 7 })) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "go around in circles").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    let error = report.run.error.unwrap_or_default();
    assert!(error.contains("found nothing new"), "{error}");
    Ok(())
}

#[tokio::test]
async fn an_answer_still_in_context_is_rechecked_however_many_came_after_it() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("noted") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    for k in 0..12 {
        assert_eq!(
            answer(&client, "main", &format!("chat {k}")).await?,
            "noted"
        );
    }
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "anything new?").await?, "flagged");
    Ok(())
}

#[tokio::test]
async fn a_changed_file_reopens_only_what_cited_it_and_leaves_running_helpers_alone() -> TestResult
{
    let one = |id: &str, name: &str, arguments: serde_json::Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    let done = |id: &str, call: &str| json!({ "id": id, "state": "done", "evidence": [call] });
    let script = json!([
        { "contains": "take your time", "delay_ms": 1500, "reply": reply("helper finished") },
        { "contains": "0 pending", "seen": "helper finished", "reply": reply("all settled") },
        { "contains": "r1 [pending", "seen": "outdated, what it read has changed", "reply": one("c3", "read_file", json!({ "path": "note.txt" })), "times": 1 },
        { "contains": "r1 [pending", "seen": "violet", "reply": one("p3", "progress", json!({ "updates": [done("r1", "c3")] })) },
        { "contains": "2 settled, 1 pending", "seen": "helper finished", "reply": one("p4", "progress", json!({ "updates": [done("r3", "d1")] })) },
        { "contains": "2 settled, 1 pending", "delay_ms": 300, "reply": reply("waiting") },
        { "seen": "second page", "reply": one("p2", "progress", json!({ "updates": [done("r1", "c1"), done("r2", "c2")] })) },
        { "seen": "heliotrope", "reply": one("c2", "read_file", json!({ "path": "other.txt" })) },
        { "seen": "assigned to @sora", "reply": one("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [pending]", "reply": one("d1", "delegate", json!({ "agent": "sora", "task": "take your time" })) },
        { "contains": "No requirements recorded", "reply": one("p1", "progress", json!({ "updates": [
            { "id": "r1", "state": "pending", "text": "the note" },
            { "id": "r2", "state": "pending", "text": "the other page" },
            { "id": "r3", "state": "pending", "text": "what the helper finds" } ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(fixture.temp.path().join("work/other.txt"), "second page")?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let budget = Budget {
        tokens: 1_000_000,
        calls: Some(40),
        active_secs: 600,
        deadline: None,
        helpers: 2,
        review: false,
        grows: false,
        edits: false,
    };
    let run = client
        .start("main", "settle everything", Some(budget))
        .await?;
    let settled = |r: &RunReport| {
        r.objective.as_ref().is_some_and(|o| {
            o.requirements
                .iter()
                .filter(|q| q.state == RequirementState::Done)
                .count()
                == 2
        })
    };
    client.until(run, settled).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all settled"),
        "{report:?}"
    );
    let reads = report
        .steps
        .iter()
        .filter(|s| s.label.contains("other.txt"))
        .count();
    assert_eq!(reads, 1, "an unrelated file is not read again");
    let helpers = report.objective.ok_or("no objective")?.helpers;
    assert_eq!(helpers.len(), 1, "the helper kept working");
    assert_eq!(report.children[0].status, RunState::Completed);
    assert_eq!(report.repairs.len(), 1);
    assert_eq!(report.repairs[0].dropped_calls, 1);
    Ok(())
}

#[tokio::test]
async fn a_rule_typed_in_a_turn_that_never_finished_reaches_the_next_one() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "now?", "seen": "never touch the config",
          "times": 1, "reply": reply("kept one") },
        { "role": "user", "contains": "then?", "seen": "keep tabs in the makefile",
          "times": 1, "reply": reply("kept both") },
        { "role": "user", "contains": "?", "reply": reply("lost") },
        { "role": "user", "contains": "keep tabs", "reply": { "terminal_error": "boom" } },
        { "role": "user", "contains": "never touch the config", "delay_ms": 60_000,
          "reply": reply("too late") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let log = "a long pasted log line\n".repeat(200);
    let run = client
        .submit("main", &format!("{log}never touch the config"))
        .await?;
    client
        .until(run, |r| r.run.status == RunState::Running)
        .await?;
    client.call(Request::Cancel { run }).await?;
    client.finished(run).await?;
    assert_eq!(answer(&client, "main", "and now?").await?, "kept one");

    let failed = client.submit("main", "keep tabs in the makefile").await?;
    let report = client.finished(failed).await?;
    assert_eq!(report.run.status, RunState::Failed, "{report:?}");
    assert_eq!(answer(&client, "main", "and then?").await?, "kept both");
    Ok(())
}
