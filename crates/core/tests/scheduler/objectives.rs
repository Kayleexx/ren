use super::*;

#[tokio::test]
async fn an_objective_keeps_working_while_a_helper_reports_and_finishes_only_with_evidence()
-> TestResult {
    let script = json!([
        { "contains": "[done, evidenced", "reply": reply("the word is heliotrope, from @sora") },
        { "contains": "Helpers still working", "reply": reply("waiting for @sora") },
        { "contains": "r1 [pending]", "seen": "Report from @sora",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
        { "contains": "r1 [pending]",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "find the word in note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "contains": "find the word in note.txt", "role": "user", "delay_ms": 200, "reply": reply("heliotrope") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client
        .start("main", "find the word", Some(budget(50)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("the word is heliotrope, from @sora")
    );
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.requirements.len(), 1);
    assert_eq!(objective.requirements[0].state, RequirementState::Done);
    assert_eq!(objective.requirements[0].support, Some(Support::Current));
    assert_eq!(objective.active_helpers(), 0);
    assert_eq!(objective.helpers.len(), 1);
    assert!(
        objective.spent.calls >= 5 && objective.spent.tokens > 0,
        "{:?}",
        objective.spent
    );
    Ok(())
}

#[tokio::test]
async fn an_objective_out_of_budget_waits_for_the_user_and_continues_when_raised() -> TestResult {
    let mut rules = vec![json!({ "seen": "page 5.", "reply": reply("all pages read") })];
    for k in (0..5).rev() {
        rules.push(json!({ "seen": format!("page {k}."),
            "reply": calls("read_file", json!({ "path": format!("f{}.txt", k + 1) })) }));
    }
    rules.push(json!({ "reply": calls("read_file", json!({ "path": "f0.txt" })) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    for k in 0..=5 {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    let run = client
        .start("main", "read every page", Some(budget(3)))
        .await?;
    let stopped = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
                && r.run.status == RunState::Waiting
        })
        .await?;
    let objective = stopped.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Budget));
    assert_eq!(objective.spent.calls, 3);
    client.objective(run, ObjectiveAction::Pause).await?;
    client
        .objective(run, ObjectiveAction::Raise { budget: budget(20) })
        .await?;
    let paused = client.inspect(run).await?;
    assert_eq!(
        paused.objective.and_then(|o| o.stop),
        Some(ObjectiveStop::Paused)
    );
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all pages read"),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_identical_assignment_reuses_a_report_only_while_what_it_read_is_unchanged() -> TestResult
{
    for change in [false, true] {
        let script = json!([
            { "contains": "[done", "reply": reply("finished") },
            { "contains": "Helpers still working", "reply": reply("waiting") },
            { "seen": "as d2", "contains": "r1 [pending]",
              "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d2"] })) },
            { "seen": "Report from @sora", "contains": "r1 [pending]", "delay_ms": 400,
              "reply": call("d2", "delegate", json!({ "agent": "sora", "task": "Read note.txt" })) },
            { "contains": "r1 [pending]",
              "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "read note.txt" })) },
            { "contains": "No requirements recorded",
              "reply": call("p1", "progress", json!({ "id": "r1", "text": "read it", "state": "pending" })) },
            { "role": "user", "contains": "note.txt", "reply": calls("read_file", json!({ "path": "note.txt" })) },
            { "role": "tool", "reply": reply("it says something") }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client.agent("sora").await?;
        client.allow_delegation("main").await?;
        let run = client
            .start("main", "read the note twice", Some(budget(60)))
            .await?;
        if change {
            client
                .until(run, |r| {
                    r.children.iter().any(|c| c.status == RunState::Completed)
                })
                .await?;
            std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
        }
        let report = client.finished(run).await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("finished"),
            "change {change}: {report:?}"
        );
        let helpers = report.objective.ok_or("no objective")?.helpers.len();
        assert_eq!(helpers > 1, change, "{helpers} helpers");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "stress: cargo test --release -p runtime --test scheduler thousand -- --ignored --nocapture"]
async fn an_objective_runs_a_thousand_turns_with_a_bounded_prompt() -> TestResult {
    let turns: usize = std::env::var("REN_STRESS_TURNS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(1000);
    let settled: usize = std::env::var("REN_STRESS_REQUIREMENTS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let read = |k: usize| calls("read_file", json!({ "path": format!("p/{k}.txt") }));
    let mut rules =
        vec![json!({ "seen": format!("page {turns}."), "reply": reply("read the whole book") })];
    for k in (0..turns).rev() {
        let mut next = read(k + 1);
        if k < settled {
            let done = json!({ "updates": [{ "id": format!("r{k}"), "state": "done",
                "evidence": [format!("page {k}. words to fill")], "note": format!("page {k} read") }] });
            next["response"]["tool_calls"]
                .as_array_mut()
                .ok_or("no calls")?
                .insert(
                    0,
                    json!({ "id": format!("s{k}"), "name": "progress", "arguments": done }),
                );
        }
        rules.push(json!({ "seen": format!("page {k}."), "reply": next }));
    }
    if settled > 0 {
        let all: Vec<serde_json::Value> = (0..settled)
            .map(|k| json!({ "id": format!("r{k}"), "text": format!("page {k} is read"), "state": "pending" }))
            .collect();
        rules.push(json!({ "contains": "No requirements recorded",
            "reply": calls("progress", json!({ "updates": all })) }));
    }
    rules.push(json!({ "reply": read(0) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    std::fs::create_dir(fixture.temp.path().join("work/p"))?;
    for k in 0..=turns {
        let text = format!("page {k}. {}", "words to fill the page ".repeat(40));
        std::fs::write(fixture.temp.path().join(format!("work/p/{k}.txt")), text)?;
    }
    let client = fixture.start().await?;
    let started = Instant::now();
    let budget = Budget {
        tokens: 100_000_000,
        calls: None,
        active_secs: 3600,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
    };
    let run = client
        .start("main", "read the book page by page", Some(budget))
        .await?;
    let mut marks = vec![(Duration::ZERO, 0)];
    let report = loop {
        let report = client.inspect(run).await?;
        let calls = report
            .objective
            .as_ref()
            .map_or(0, |o| o.spent.calls as usize);
        marks.push((started.elapsed(), calls));
        if report.run.status != RunState::Running && report.run.status != RunState::Queued {
            break report;
        }
        if started.elapsed() > Duration::from_secs(3600) {
            return Err(format!("unfinished after {calls} calls").into());
        }
        sleep(Duration::from_secs(1)).await;
    };
    for pair in marks.windows(2).step_by((marks.len() / 10).max(1)) {
        let ((t0, c0), (t1, c1)) = (pair[0], pair[1]);
        if c1 > c0 {
            let each = (t1 - t0).as_secs_f64() * 1000.0 / (c1 - c0) as f64;
            eprintln!("calls {c0:>6}..{c1:<6} {each:>7.2} ms per call");
        }
    }
    assert_eq!(
        report.run.result.as_deref(),
        Some("read the whole book"),
        "{:?}",
        report.run.error
    );
    let lens = |call| {
        client.call(Request::Context {
            run,
            call: Some(call),
        })
    };
    let (Response::Context(middle), Response::Context(last)) =
        (lens(turns as u32 / 2).await?, lens(turns as u32 + 1).await?)
    else {
        return Err("no context".into());
    };
    assert!(
        last.estimated <= last.budget,
        "{} of {}",
        last.estimated,
        last.budget
    );
    assert!(
        last.estimated <= middle.estimated * 3 / 2,
        "{} then {}",
        middle.estimated,
        last.estimated
    );
    eprintln!(
        "{} calls in {:?}; prompt at the middle call {} tokens, at the last {} of {}",
        turns + 1,
        started.elapsed(),
        middle.estimated,
        last.estimated,
        last.budget
    );
    Ok(())
}

#[tokio::test]
async fn helpers_working_at_once_never_spend_past_the_shared_budget() -> TestResult {
    let mut rules = vec![
        json!({ "contains": "Helpers still working", "reply": reply("waiting") }),
        json!({ "contains": "No requirements recorded", "reply": { "response": {
            "finish_reason": "tool_calls", "tool_calls": (0..4).map(|k| json!({
                "id": format!("d{k}"), "name": "delegate",
                "arguments": { "agent": format!("h{k}"), "task": format!("survey part {k}") } })).collect::<Vec<_>>() } } }),
    ];
    for k in (0..40).rev() {
        rules.push(json!({ "seen": format!("page {k}."), "delay_ms": 20,
            "reply": calls("read_file", json!({ "path": format!("f{}.txt", k + 1) })) }));
    }
    rules.push(json!({ "contains": "survey part", "reply": calls("read_file", json!({ "path": "f0.txt" })) }));
    let fixture = Fixture::new(Machine::with(8, 8 * GIB), json!(rules))?;
    for k in 0..=40 {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    for k in 0..4 {
        client.agent(&format!("h{k}")).await?;
    }
    client.allow_delegation("main").await?;
    let mut limited = budget(12);
    limited.helpers = 4;
    let run = client
        .start("main", "survey everything", Some(limited))
        .await?;
    let report = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
        })
        .await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Budget));
    sleep(Duration::from_millis(300)).await;
    let settled = client.inspect(run).await?.objective.ok_or("no objective")?;
    assert_eq!(settled.spent.calls, 12, "{:?}", settled.spent);
    assert!(settled.helpers.len() == 4);
    Ok(())
}

#[tokio::test]
async fn an_objective_interrupted_while_its_helper_works_finishes_once_after_restart() -> TestResult
{
    let script = json!([
        { "contains": "[done, evidenced", "reply": reply("done after restart") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "r1 [pending]", "seen": "Report from @sora",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
        { "contains": "r1 [pending]",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "find the word in note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "contains": "find the word in note.txt", "role": "user", "delay_ms": 400, "reply": reply("heliotrope") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client
        .start("main", "find the word", Some(budget(50)))
        .await?;
    client
        .until(run, |r| {
            r.children.iter().any(|c| c.status == RunState::Running)
        })
        .await?;
    client.runtime.shutdown().await;
    drop(client);
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("done after restart"),
        "{report:?}"
    );
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.helpers.len(), 1, "the helper ran once");
    assert_eq!(objective.requirements[0].support, Some(Support::Current));
    Ok(())
}

#[tokio::test]
async fn an_objective_may_think_for_many_turns_but_not_repeat_itself_forever() -> TestResult {
    let thoughts = [
        "First I compare the storage options against the latency goal.",
        "Second, the write amplification of each engine matters most here.",
        "Third, recovery time after a crash favours the journal approach.",
        "Fourth, memory overhead rules out keeping every index resident.",
        "Fifth, the operational burden of compaction tuning is a real cost.",
        "Sixth, licensing of the embedded engines is acceptable for both.",
        "Seventh, benchmarks from the notes show steady tail latency.",
        "Eighth, the remaining question is how backups interact with snapshots.",
        "Ninth, snapshot isolation answers that question without extra locks.",
        "Tenth, I now have enough to conclude.",
    ];
    let mut rules = vec![
        json!({ "contains": "[done", "reply": reply("SQLite fits") }),
        json!({ "contains": "No requirements recorded",
                "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) }),
    ];
    for thought in thoughts {
        rules.push(json!({ "contains": "r1 [pending]", "times": 1, "reply": reply(thought) }));
    }
    rules.push(json!({ "contains": "r1 [pending]",
        "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["none"], "note": "reasoned from the notes" })) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "pick a storage engine", Some(budget(60)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("SQLite fits"),
        "{:?}",
        report.run.error
    );

    let stuck = json!([
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) },
        { "contains": "r1 [pending]", "reply": reply("I am still thinking about the answer.") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), stuck)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "pick a storage engine", Some(budget(60)))
        .await?;
    let stopped = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
        })
        .await?;
    let objective = stopped.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Stalled));
    assert!(
        objective
            .stop_detail
            .is_some_and(|d| d.contains("repeated"))
    );
    assert!(objective.spent.calls < 10, "{:?}", objective.spent);
    Ok(())
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

pub(super) fn budget(calls: u64) -> Budget {
    Budget {
        tokens: 10_000_000,
        calls: Some(calls),
        active_secs: 3600,
        deadline: None,
        helpers: 2,
        review: false,
        grows: false,
    }
}

#[tokio::test]
async fn a_requested_review_by_another_agent_comes_before_the_answer_and_is_only_advice()
-> TestResult {
    let script = json!([
        { "seen": "Report from @sora", "contains": "[done", "reply": reply("the word is heliotrope") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "[done", "seen": "independent review",
          "reply": call("v1", "delegate", json!({ "agent": "sora",
              "task": "Review: surely the word is heliotrope" })) },
        { "contains": "r1 [pending]", "seen": "heliotrope",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["c1"] })) },
        { "contains": "r1 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "role": "user", "contains": "surely", "reply": reply("biased") },
        { "role": "user", "contains": "- r1: find the word (see note.txt)",
          "reply": reply("r1: confirmed, \"the word is heliotrope\"") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let mut reviewed = budget(50);
    reviewed.review = true;
    let run = client
        .start("main", "find the word", Some(reviewed))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("the word is heliotrope"),
        "{report:?}"
    );
    let objective = report.objective.ok_or("no objective")?;
    assert!(objective.review.is_some_and(|r| r.contains("confirmed")));
    assert_eq!(objective.requirements[0].support, Some(Support::Reviewed));
    Ok(())
}

#[tokio::test]
async fn a_helper_can_ask_its_own_helper_without_blocking_and_reports_once_it_has_the_answer()
-> TestResult {
    let script = json!([
        { "contains": "[done, evidenced", "reply": reply("cobalt, via sora and mori") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "r1 [pending]", "seen": "Report from @sora",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
        { "contains": "r1 [pending]",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "find the metal; ask mori" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the metal", "state": "pending" })) },
        { "role": "user", "contains": "Report from @mori", "reply": reply("mori says cobalt") },
        { "role": "tool", "contains": "assigned to @mori", "reply": reply("asked mori, waiting") },
        { "role": "user", "contains": "find the metal; ask mori",
          "reply": call("m1", "delegate", json!({ "agent": "mori", "task": "name a metal" })) },
        { "role": "user", "contains": "name a metal", "delay_ms": 200, "reply": reply("cobalt") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.agent("mori").await?;
    client.allow_delegation("main").await?;
    client.allow_delegation("sora").await?;
    let run = client
        .start("main", "find the metal", Some(budget(50)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("cobalt, via sora and mori"),
        "{report:?}"
    );
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.helpers.len(), 2, "{:?}", objective.helpers);
    assert!(objective.helpers.iter().all(|h| h.done));
    Ok(())
}

#[tokio::test]
async fn a_requirement_may_cite_a_quote_from_a_result_instead_of_its_call_id() -> TestResult {
    let script = json!([
        { "contains": "[done, evidenced", "reply": reply("heliotrope") },
        { "contains": "r1 [pending]", "seen": "c1 = read_file",
          "reply": call("p3", "progress", json!({ "id": "r1", "state": "done", "evidence": ["note.txt says 'HELIO trope'"] })) },
        { "contains": "r1 [pending]", "seen": "heliotrope",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["a sentence nobody said"] })) },
        { "contains": "r1 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the word", Some(budget(30)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("heliotrope"),
        "{report:?}"
    );
    let requirement = &report.objective.ok_or("no objective")?.requirements[0];
    assert_eq!(requirement.evidence, ["c1"]);
    assert_eq!(requirement.support, Some(Support::Current));
    Ok(())
}

#[tokio::test]
async fn an_objective_repeating_one_call_stops_recoverably_with_the_reason() -> TestResult {
    let script = json!([
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the word", Some(budget(30)))
        .await?;
    let stopped = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
        })
        .await?;
    assert_eq!(stopped.run.status, RunState::Waiting);
    let objective = stopped.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Stalled));
    assert!(objective.stop_detail.is_some_and(|d| d.contains("repeat")));
    Ok(())
}

#[tokio::test]
async fn an_answer_written_for_an_earlier_goal_does_not_finish_a_revised_objective() -> TestResult {
    let script = json!([
        { "contains": "goal changed; it was \"find the word\"",
          "reply": reply("the colour is violet") },
        { "contains": "r1 [done", "delay_ms": 800, "reply": reply("the word is heliotrope") },
        { "reply": call("p1", "progress", json!({ "id": "r1", "text": "name it", "state": "done",
            "evidence": ["none"], "note": "a judgement" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the word", Some(budget(20)))
        .await?;
    client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| {
                o.requirements
                    .iter()
                    .any(|q| q.state == RequirementState::Done)
            })
        })
        .await?;
    tokio::time::sleep(Duration::from_millis(200)).await;
    client
        .objective(
            run,
            ObjectiveAction::Revise {
                goal: "find the colour instead".to_owned(),
                keep: Vec::new(),
            },
        )
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("the colour is violet"));
    Ok(())
}

#[tokio::test]
async fn a_requirement_recorded_for_an_earlier_goal_is_not_counted_for_the_new_one() -> TestResult {
    let script = json!([
        { "contains": "Objective (revision 2)", "reply": reply("the colour is violet") },
        { "delay_ms": 800, "reply": call("p1", "progress", json!({ "id": "r1", "text": "name the word",
            "state": "done", "evidence": ["none"], "note": "a judgement" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the word", Some(budget(20)))
        .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;
    client
        .objective(
            run,
            ObjectiveAction::Revise {
                goal: "find the colour instead".to_owned(),
                keep: Vec::new(),
            },
        )
        .await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.revision, 2);
    assert_eq!(objective.requirements[0].revision, 1);
    Ok(())
}

#[tokio::test]
async fn changing_one_requirement_keeps_the_others_and_redoes_the_answer() -> TestResult {
    for remove in [false, true] {
        let done = |id: &str| {
            json!({ "id": id, "text": format!("name {id}"), "state": "done",
            "evidence": ["none"], "note": "a judgement" })
        };
        let script = json!([
            { "contains": "r2 [pending", "reply": call("p2", "progress", json!({ "id": "r2", "state": "done",
                "evidence": ["none"], "note": "looked again" })) },
            { "contains": "Objective (revision 2)", "reply": reply("second answer") },
            { "contains": "2 settled, 0 pending", "delay_ms": 800, "reply": reply("first answer") },
            { "reply": call("p1", "progress", json!({ "updates": [done("r1"), done("r2")] })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        let run = client.start("main", "name both", Some(budget(20))).await?;
        client
            .until(run, |r| {
                r.objective
                    .as_ref()
                    .is_some_and(|o| o.requirements.len() == 2)
            })
            .await?;
        tokio::time::sleep(Duration::from_millis(200)).await;
        let change = if remove {
            ObjectiveAction::Remove {
                id: "r2".to_owned(),
            }
        } else {
            ObjectiveAction::Reword {
                id: "r2".to_owned(),
                text: "name the second thing differently".to_owned(),
            }
        };
        client.objective(run, change).await?;
        let report = client.finished(run).await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("second answer"),
            "{report:?}"
        );
        let objective = report.objective.ok_or("no objective")?;
        let [r1, r2] = objective.requirements.as_slice() else {
            return Err(format!("{objective:?}").into());
        };
        assert_eq!((r1.state, r1.revision), (RequirementState::Done, 1));
        assert_eq!(objective.goal_revision, 1);
        assert_eq!(objective.history.len(), 1);
        assert_eq!(r2.removed, remove);
        if remove {
            assert_eq!(r2.state, RequirementState::Dropped);
        } else {
            assert_eq!((r2.state, r2.revision), (RequirementState::Done, 2));
            assert_eq!(r2.text, "name the second thing differently");
        }
        let total = if remove { "of 1" } else { "of 2" };
        let shortfall = objective.shortfall().unwrap_or_default();
        assert!(
            shortfall.contains(total) && !shortfall.contains("dropped"),
            "{shortfall}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_requirement_has_one_helper_at_a_time_and_removing_it_stops_that_helper() -> TestResult {
    let script = json!([
        { "contains": "and r1: look", "role": "user", "delay_ms": 5000, "reply": reply("found") },
        { "contains": "Removed by the user, leave out: r1", "reply": reply("finished without it") },
        { "seen": "already assigned to @sora", "reply": reply("waiting") },
        { "seen": "as d1", "contains": "r1 [pending",
          "reply": call("d2", "delegate", json!({ "agent": "max", "task": "check it too", "requirements": ["r1"] })) },
        { "contains": "r1 [pending",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "and r1: look", "requirements": ["r1"] })) },
        { "reply": call("p1", "progress", json!({ "id": "r1", "text": "look", "state": "pending" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.agent("max").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "look", Some(budget(30))).await?;
    let waiting = client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let objective = waiting.objective.ok_or("no objective")?;
    assert_eq!(objective.helpers.len(), 1, "{objective:?}");
    assert_eq!(
        objective.requirements[0]
            .assignee
            .as_ref()
            .map(AgentName::as_str),
        Some("sora")
    );
    client
        .objective(
            run,
            ObjectiveAction::Remove {
                id: "r1".to_owned(),
            },
        )
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("finished without it"),
        "{report:?}"
    );
    assert!(
        report
            .children
            .iter()
            .all(|c| c.status == RunState::Cancelled),
        "{:?}",
        report.children
    );
    Ok(())
}

#[tokio::test]
async fn always_allow_answers_every_waiting_question_it_covers_and_nothing_else() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "ask main",
          "reply": calls("delegate", json!({ "agent": "main", "task": "read two" })) },
        { "role": "user", "contains": "read", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.agent("max").await?;
    client.allow_delegation("sora").await?;
    client.permit("main", "read_file", Permission::Ask).await?;
    client.permit("max", "read_file", Permission::Ask).await?;
    let first = client.start("main", "read one", None).await?;
    let second = client.start("sora", "ask main", None).await?;
    let other = client.start("max", "read three", None).await?;
    let mut asked = Vec::new();
    for _ in 0..200 {
        asked = client.activity().await?.approvals;
        if asked.len() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(asked.len(), 3, "{asked:?}");
    client
        .permit("main", "read_file", Permission::Allow)
        .await?;
    client.finished(first).await?;
    client.finished(second).await?;
    let left = client.activity().await?.approvals;
    assert!(left.len() == 1 && left[0].run == other, "{left:?}");
    Ok(())
}

#[tokio::test]
async fn an_answered_question_does_not_wait_for_a_busy_helper() -> TestResult {
    let script = json!([
        { "contains": "slow work", "role": "user", "delay_ms": 8000, "reply": reply("slow result") },
        { "contains": "Helpers still working", "seen": "heliotrope", "reply": reply("waiting") },
        { "seen": "as d1", "contains": "r1 [pending",
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [pending",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "slow work" })) },
        { "reply": call("p1", "progress", json!({ "id": "r1", "text": "look", "state": "pending" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    client.permit("main", "read_file", Permission::Ask).await?;
    let run = client.start("main", "look", Some(budget(30))).await?;
    client.until(run, |r| !r.approvals.is_empty()).await?;
    let operation = client.inspect(run).await?.approvals[0].operation;
    client
        .call(Request::Decide {
            operation,
            decision: Decision::AllowOnce,
        })
        .await?;
    let report = client
        .until(run, |r| {
            r.steps
                .iter()
                .any(|s| s.label.starts_with("read_file") && s.status == "succeeded")
        })
        .await?;
    assert!(
        report
            .children
            .iter()
            .any(|c| c.status != RunState::Completed),
        "{:?}",
        report.children
    );
    Ok(())
}

#[tokio::test]
async fn rewording_a_requirement_drops_the_check_written_for_the_old_wording() -> TestResult {
    let script = json!([
        { "contains": "r1 [done", "reply": reply("finished") },
        { "contains": "changed it while you worked", "reply": call("p2", "progress", json!({ "id": "r1",
            "state": "done", "evidence": ["none"], "note": "a judgement now" })) },
        { "contains": "r1 [pending", "delay_ms": 800, "reply": reply("not yet") },
        { "reply": call("p1", "progress", json!({ "id": "r1", "text": "the note says violet", "state": "done",
            "evidence": ["none"], "note": "checked",
            "check": { "path": "note.txt", "contains": "violet" } })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "read", Some(budget(20))).await?;
    client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| {
                o.requirements.iter().any(|q| {
                    q.note
                        .as_deref()
                        .is_some_and(|n| n.contains("check did not pass"))
                })
            })
        })
        .await?;
    client
        .objective(
            run,
            ObjectiveAction::Reword {
                id: "r1".to_owned(),
                text: "say whether the note is short".to_owned(),
            },
        )
        .await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        objective.requirements[0].state,
        RequirementState::Done,
        "{objective:?}"
    );
    Ok(())
}

#[tokio::test]
async fn what_needs_the_user_survives_a_restart_and_takes_one_answer() -> TestResult {
    let script = json!([
        { "contains": "ask first", "role": "user", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("read it") },
        { "reply": call("p1", "progress", json!({ "id": "r1", "text": "one", "state": "pending" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("sora", "read_file", Permission::Ask).await?;
    let asked = client.start("sora", "ask first", None).await?;
    let mut goals = Vec::new();
    for k in 0..12 {
        client.agent(&format!("g{k}")).await?;
        let task = format!("goal {k}");
        goals.push(
            client
                .start(&format!("g{k}"), &task, Some(budget(1)))
                .await?,
        );
    }
    for run in &goals {
        client
            .until(*run, |r| {
                r.run.status == RunState::Waiting
                    && r.objective.as_ref().is_some_and(|o| o.stop.is_some())
            })
            .await?;
    }
    client.until(asked, |r| !r.approvals.is_empty()).await?;
    client
        .objective(
            goals[0],
            ObjectiveAction::Add {
                text: "two".to_owned(),
            },
        )
        .await?;
    let workspace = client.workspace;
    client.runtime.shutdown().await;
    let mut client = fixture.start().await?;
    client.workspace = workspace;
    let view = client.activity().await?;
    assert_eq!(view.stopped.len(), 12, "{:?}", view.stopped);
    assert_eq!(view.approvals.len(), 1);
    let kept = client
        .inspect(goals[0])
        .await?
        .objective
        .ok_or("no objective")?;
    assert_eq!((kept.revision, kept.history.len()), (2, 1));
    let answer = || {
        client.call(Request::Decide {
            operation: view.approvals[0].operation,
            decision: Decision::Deny,
        })
    };
    let (first, second) = tokio::join!(answer(), answer());
    assert!(first.is_ok() != second.is_ok(), "{first:?} {second:?}");
    client.finished(asked).await?;
    client.call(Request::Cancel { run: goals[0] }).await?;
    let view = client.activity().await?;
    assert!(
        view.approvals.is_empty() && view.stopped.len() == 11,
        "{view:?}"
    );
    Ok(())
}

fn done(id: &str) -> serde_json::Value {
    json!({ "id": id, "state": "done", "evidence": ["none"], "note": "judged" })
}

fn pending(id: &str, after: &[&str]) -> serde_json::Value {
    json!({ "id": id, "text": format!("part {id}"), "state": "pending", "after": after })
}

fn requirement<'a>(view: &'a ObjectiveView, id: &str) -> TestResult<&'a RequirementView> {
    Ok(view
        .requirements
        .iter()
        .find(|r| r.id == id)
        .ok_or("no such requirement")?)
}

#[tokio::test]
async fn a_requirement_is_neither_finished_nor_assigned_before_what_it_needs() -> TestResult {
    let script = json!([
        { "seen": "recorded r2: done", "reply": reply("finished") },
        { "seen": "there is no requirement zz", "reply": call("p3", "progress",
            json!({ "updates": [done("r1"), done("r2")] })) },
        { "seen": "do not assign r2 yet", "reply": call("d2", "delegate",
            json!({ "agent": "sora", "task": "do it", "requirements": ["zz"] })) },
        { "seen": "not recorded: r2 waits for r1", "reply": call("d1", "delegate",
            json!({ "agent": "sora", "task": "do it", "requirements": ["r2"] })) },
        { "seen": "would make a cycle", "reply": call("p2", "progress",
            json!({ "updates": [done("r2")] })) },
        { "reply": call("p1", "progress", json!({ "updates": [
            pending("r1", &[]), pending("r2", &["r1"]),
            { "id": "r1", "state": "pending", "after": ["r2"] } ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "two steps", Some(budget(20))).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished"), "{report:?}");
    assert!(report.children.is_empty(), "{report:?}");
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(requirement(&objective, "r2")?.after, ["r1"]);
    assert_eq!(requirement(&objective, "r2")?.state, RequirementState::Done);
    assert!(requirement(&objective, "r1")?.after.is_empty());
    client.runtime.shutdown().await;
    let client = fixture.start().await?;
    let kept = client.inspect(run).await?.objective.ok_or("no objective")?;
    assert_eq!(kept.requirements, objective.requirements);
    Ok(())
}

#[tokio::test]
async fn changing_what_something_needs_reopens_it_and_a_rewrite_keeps_what_the_user_keeps()
-> TestResult {
    let script = json!([
        { "reply": call("p1", "progress", json!({ "updates": [
            pending("r1", &[]), pending("r2", &["r1"]), pending("r3", &["r4?"]), pending("r4", &[]),
            done("r1"), done("r2"),
            { "id": "r4", "state": "blocked", "note": "no access" }, done("r3") ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "four parts", Some(budget(1))).await?;
    let stopped = client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?
        .objective
        .ok_or("no objective")?;
    for id in ["r1", "r2", "r3"] {
        assert_eq!(
            requirement(&stopped, id)?.state,
            RequirementState::Done,
            "{id}"
        );
    }

    let reworded = client
        .objective(
            run,
            ObjectiveAction::Reword {
                id: "r1".into(),
                text: "something else".into(),
            },
        )
        .await?;
    let second = requirement(&reworded, "r2")?;
    assert_eq!(second.state, RequirementState::Pending);
    assert_eq!(second.waits, ["r1"]);
    assert_eq!(requirement(&reworded, "r3")?.state, RequirementState::Done);

    let rewritten = client
        .objective(
            run,
            ObjectiveAction::Revise {
                goal: "another goal".into(),
                keep: vec!["r3".into()],
            },
        )
        .await?;
    assert_eq!(
        requirement(&rewritten, "r3")?.revision,
        rewritten.goal_revision
    );
    assert!(requirement(&rewritten, "r4")?.revision < rewritten.goal_revision);
    let history = rewritten.history.last().ok_or("no history")?;
    assert!(history.contains("kept r3"), "{history}");
    Ok(())
}

#[tokio::test]
async fn a_kept_part_is_not_done_again_when_only_what_it_needs_is_redone() -> TestResult {
    let script = json!([
        { "seen": "another goal", "reply": call("p2", "progress", json!({ "updates": [done("r1")] })) },
        { "reply": call("p1", "progress", json!({ "updates": [
            pending("r1", &[]), pending("r2", &["r1"]), done("r1"), done("r2") ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "two parts", Some(budget(1))).await?;
    client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    client
        .objective(
            run,
            ObjectiveAction::Revise {
                goal: "another goal".into(),
                keep: vec!["r2".into()],
            },
        )
        .await?;
    client
        .objective(run, ObjectiveAction::Raise { budget: budget(2) })
        .await?;
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client
        .until(run, |r| {
            r.run.status == RunState::Waiting
                && r.objective.as_ref().is_some_and(|o| {
                    o.requirements
                        .iter()
                        .any(|r| r.id == "r1" && r.revision == o.goal_revision)
                })
        })
        .await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(requirement(&objective, "r1")?.state, RequirementState::Done);
    assert_eq!(
        requirement(&objective, "r2")?.state,
        RequirementState::Pending
    );
    Ok(())
}

#[tokio::test]
async fn several_refused_updates_list_what_can_be_cited_only_once() -> TestResult {
    let marked = |text: &str| {
        call(
            "p2",
            "progress",
            json!({ "updates": [{ "id": "r9", "text": text, "state": "pending" }] }),
        )
    };
    let script = json!([
        { "seen": "recorded r9", "reply": reply("noted") },
        { "seen": "as listed above", "reply": marked("listed once") },
        { "seen": "not recorded", "reply": marked("listed every time") },
        { "reply": call("p1", "progress", json!({ "updates": [
            { "id": "r1", "text": "one", "state": "done", "evidence": ["nowhere to be found"] },
            { "id": "r2", "text": "two", "state": "done", "evidence": ["also not anywhere"] } ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "two parts", Some(budget(2))).await?;
    let report = client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(requirement(&objective, "r9")?.text, "listed once");
    Ok(())
}

#[tokio::test]
async fn a_short_value_counts_beside_the_name_and_reconfirming_a_proven_part_is_quiet() -> TestResult
{
    let script = json!([
        { "seen": "recorded r3", "reply": reply("finished") },
        { "seen": "would count", "reply": call("p3", "progress", json!({ "updates": [
            { "id": "r1", "state": "done", "evidence": ["7"] },
            { "id": "r3", "text": "three", "state": "dropped", "note": "not needed" } ] })) },
        { "seen": "OTHER", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the value of BURST", "state": "done", "evidence": ["10"] },
            { "id": "r2", "text": "the size of BURST", "state": "done", "evidence": ["99"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(
        fixture.temp.path().join("work/limits.rs"),
        "pub const BURST: u32 = 10;\npub const OTHER: u32 = 99;\n",
    )?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limit", Some(budget(12)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished"), "{report:?}");
    let objective = report.objective.ok_or("no objective")?;
    let first = requirement(&objective, "r1")?;
    assert_eq!(first.state, RequirementState::Done);
    assert!(!first.evidence.is_empty(), "{first:?}");
    assert!(requirement(&objective, "r2").is_err());
    Ok(())
}

#[tokio::test]
async fn a_quote_without_a_trailing_comma_and_a_double_encoded_update_are_understood() -> TestResult
{
    let inner = json!({ "updates": [{ "id": "r1", "text": "the variants of Rejected",
        "state": "done", "evidence": ["enum Rejected { Empty, TooLarge }"] }] });
    let script = json!([
        { "seen": "recorded r1", "reply": reply("finished") },
        { "seen": "TooLarge,", "reply": call("p2", "progress",
            json!({ "updates": inner.to_string() })) },
        { "reply": call("p1", "read_file", json!({ "path": "upload.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(
        fixture.temp.path().join("work/upload.rs"),
        "pub enum Rejected {\n    Empty,\n    TooLarge,\n}\n",
    )?;
    let client = fixture.start().await?;
    let run = client.start("main", "name them", Some(budget(8))).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(requirement(&objective, "r1")?.state, RequirementState::Done);
    Ok(())
}

#[tokio::test]
async fn an_answer_given_too_early_is_refused_out_loud() -> TestResult {
    let script = json!([
        { "seen": "recorded r1: blocked", "reply": reply("finished") },
        { "seen": "was not accepted: r1 is still open", "reply": call("p2", "progress",
            json!({ "updates": [{ "id": "r1", "state": "blocked", "note": "cannot" }] })) },
        { "seen": "recorded r1: pending", "reply": reply("here is my answer") },
        { "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "text": "one", "state": "pending" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "one part", Some(budget(8))).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished"), "{report:?}");
    assert_eq!(report.spent.model_calls, 4);
    Ok(())
}

#[tokio::test]
async fn a_claim_is_never_its_own_proof_and_names_or_line_numbers_are_not_values() -> TestResult {
    let script = json!([
        { "seen": "recorded r9", "reply": reply("noted") },
        { "seen": "not recorded", "reply": call("p3", "progress",
            json!({ "updates": [{ "id": "r9", "text": "nine", "state": "pending" }] })) },
        { "seen": "max_retries", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "state": "done",
              "text": "Confirm `max_retries` rejects expired tokens" },
            { "id": "r2", "text": "default of max_retries", "state": "done", "evidence": ["2"] } ] })) },
        { "reply": call("p1", "search_files", json!({ "query": "max_retries" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(
        fixture.temp.path().join("work/a.rs"),
        "// one\n// max_retries: see below\n",
    )?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "check retries", Some(budget(4)))
        .await?;
    let report = client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let objective = report.objective.ok_or("no objective")?;
    for id in ["r1", "r2"] {
        assert!(requirement(&objective, id).is_err(), "{id}: {objective:?}");
    }
    Ok(())
}

async fn checked(client: &Client, run: RunId) -> TestResult<KeptView> {
    let request = Request::Check {
        workspace: client.workspace,
        run: Some(run),
    };
    match client.call(request).await? {
        Response::Kept(mut views) => views.pop().ok_or_else(|| "nothing is kept".into()),
        other => Err(format!("{other:?}").into()),
    }
}

#[tokio::test]
async fn a_kept_goal_says_which_part_stopped_holding_without_asking_a_model() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the limit is 60 and the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the value of RATE_LIMIT", "state": "done", "evidence": ["60"] },
            { "id": "r2", "text": "the value of BURST_SIZE", "state": "done",
              "evidence": ["pub const BURST_SIZE: u32 = 10;"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.rs");
    let rate = "pub const RATE_LIMIT: u32 = 60;\n";
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::write(&file, format!("{rate}{burst}"))?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    let calls = client
        .finished(run)
        .await?
        .objective
        .ok_or("no objective")?
        .spent
        .calls;

    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);

    std::fs::write(&file, format!("// limits\n{rate}{burst}"))?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);

    std::fs::write(&file, format!("{rate}pub const BURST_SIZE: u32 = 25;\n"))?;
    let view = checked(&client, run).await?;
    assert_eq!(view.holding, Holding::Broken);
    let holding: Vec<(&str, Holding)> = view
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.holding))
        .collect();
    assert_eq!(holding, [("r1", Holding::Holds), ("r2", Holding::Broken)]);
    assert_eq!(view.items[1].changed, ["limits.rs"]);

    std::fs::remove_file(&file)?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Broken);
    let spent = client.inspect(run).await?.objective.ok_or("no objective")?;
    assert_eq!(spent.spent.calls, calls);
    Ok(())
}

#[tokio::test]
async fn a_plain_answer_breaks_when_a_line_it_quotes_is_gone() -> TestResult {
    let line = "pub const TIMEOUT: u32 = 30;";
    for (answer, when_gone) in [
        (
            format!("It is 30 (`limits.rs` says `{line}`)."),
            Holding::Broken,
        ),
        (
            format!("In limits.rs:\n```rust\n{line}\n```"),
            Holding::Broken,
        ),
        (
            "`TIMEOUT` is 30, see `never = there`.".to_owned(),
            Holding::Changed,
        ),
    ] {
        let script = json!([
            { "role": "tool", "reply": reply(&answer) },
            { "role": "user", "reply": calls("read_file", json!({ "path": "limits.rs" })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let file = fixture.temp.path().join("work/limits.rs");
        std::fs::write(&file, format!("{line}\n"))?;
        let client = fixture.start().await?;
        let run = client.submit("main", "what is the timeout").await?;
        client.finished(run).await?;
        client.call(Request::Keep { run, on: true }).await?;
        assert_eq!(checked(&client, run).await?.holding, Holding::Holds);
        std::fs::write(&file, "pub const TIMEOUT: u32 = 300;\n")?;
        let view = checked(&client, run).await?;
        assert_eq!(view.holding, when_gone, "{answer}");
        let quote = view.items[0].quote.as_deref();
        assert_eq!(quote, (when_gone == Holding::Broken).then_some(line));
        client.runtime.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn json_answers_attached_files_and_follow_ups_are_compared_too() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "hello", "reply": reply("hi, `max_users = 9`") },
        { "role": "user", "contains": "as json",
          "reply": reply(r#"{"max_users":250,"name":"acme"}"#) },
        { "role": "user", "contains": "again", "reply": reply("As said, `max_users = 250`.") },
        { "role": "user", "reply": reply("The limit is `max_users = 250`.") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.toml");
    let was = "[plan]\nname = \"acme\"\nmax_users = 250\n";
    std::fs::write(&file, was)?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for asked in [
        "what is the limit in @limits.toml",
        "say it again",
        "the limit in @limits.toml as json",
        "hello",
    ] {
        let run = client.submit("main", asked).await?;
        client.finished(run).await?;
        client.call(Request::Keep { run, on: true }).await?;
        runs.push((run, asked));
    }
    let (unread, _) = runs.pop().ok_or("no runs")?;
    let view = checked(&client, unread).await?;
    assert_eq!(view.holding, Holding::Unproven, "{view:?}");
    for (run, asked) in &runs {
        let view = checked(&client, *run).await?;
        assert_eq!(view.holding, Holding::Holds, "{asked}: {view:?}");
    }
    std::fs::write(&file, was.replace("250", "500"))?;
    for (run, asked) in &runs {
        let view = checked(&client, *run).await?;
        assert_eq!(view.holding, Holding::Broken, "{asked}: {view:?}");
    }
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_goal_that_did_nothing_is_not_called_finished_or_true() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("It says \"the queue holds 40 jobs\". I could not send it.") },
        { "seen": "the queue holds", "reply": call("p1", "progress", json!({ "updates": [
            { "id": "r1", "text": "send the mail", "state": "blocked", "note": "no mail tool" } ] })) },
        { "reply": call("r0", "read_file", json!({ "path": "queue.md" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let queue = fixture.temp.path().join("work/queue.md");
    std::fs::write(queue, "the queue holds 40 jobs\n")?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "send the mail", Some(budget(8)))
        .await?;
    let report = client.finished(run).await?;
    assert!(report.run.unmet, "{:?}", report.run);
    client.call(Request::Keep { run, on: true }).await?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Unproven);

    let more = "@a.md @b.md @c.md @d.md @e.md @f.md";
    for name in ["a", "b", "c", "d", "e", "f"] {
        let file = fixture.temp.path().join(format!("work/{name}.md"));
        std::fs::write(file, "text\n")?;
    }
    let refused = client.submit("main", more).await;
    let refused = refused.err().ok_or("the sixth file was dropped")?;
    assert!(refused.to_string().contains("@f.md"), "{refused}");
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_sentence_quoted_in_the_note_is_what_gets_rechecked() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the burst size", "state": "done", "evidence": ["p1"],
              "note": "it says \"pub const BURST_SIZE: u32 = 10;\" and \"never on the page\"" } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.rs");
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::write(&file, burst)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    client.finished(run).await?;

    std::fs::write(&file, format!("// an advert\n{burst}"))?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);
    std::fs::write(&file, "pub const BURST_SIZE: u32 = 25;\n")?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Broken);
    Ok(())
}

#[tokio::test]
async fn a_quote_sent_line_by_line_counts_only_when_the_lines_are_together() -> TestResult {
    let script = json!([
        { "seen": "not usable as evidence: invented", "reply": reply("noted") },
        { "seen": "recorded r2", "reply": call("p3", "progress", json!({ "updates": [
            { "id": "r3", "text": "three", "state": "done",
              "evidence": ["pub enum Rejected {", "invented"] } ] })) },
        { "seen": "TooLarge,", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "one", "state": "done",
              "evidence": ["pub enum Rejected {", "    Empty,", "    TooLarge,", "}"] },
            { "id": "r2", "text": "two", "state": "done",
              "evidence": ["Rejected {\\n    Empty,\\n    TooLarge,\\n}"] },
            { "id": "r4", "text": "four", "state": "done",
              "evidence": ["pub enum Rejected {", "    Empty,", "    TooLarge,"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "upload.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(
        fixture.temp.path().join("work/upload.rs"),
        "pub enum Rejected {\n    Empty,\n    TooLarge,\n}\n",
    )?;
    let client = fixture.start().await?;
    let run = client.start("main", "name them", Some(budget(4))).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    for id in ["r1", "r2", "r4"] {
        assert_eq!(requirement(&objective, id)?.state, RequirementState::Done);
    }
    assert!(requirement(&objective, "r3").is_err(), "{objective:?}");
    Ok(())
}

async fn broken(client: &Client, wanted: usize) -> TestResult<Vec<protocol::BrokenView>> {
    for _ in 0..200 {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if view.broken.len() == wanted {
            return Ok(view.broken);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err(format!("never saw {wanted} broken results").into())
}

#[tokio::test]
async fn a_kept_result_notices_by_itself_when_a_cited_file_changes() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the value of BURST_SIZE", "state": "done",
              "evidence": ["pub const BURST_SIZE: u32 = 10;"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "src/limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let folder = fixture.temp.path().join("work/src");
    let file = folder.join("limits.rs");
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::create_dir_all(&folder)?;
    std::fs::write(&file, burst)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    broken(&client, 0).await?;

    std::fs::write(folder.join("next"), "pub const BURST_SIZE: u32 = 25;\n")?;
    std::fs::rename(folder.join("next"), &file)?;
    let found = broken(&client, 1).await?;
    assert_eq!((found[0].run, found[0].broken, found[0].total), (run, 1, 1));

    std::fs::write(&file, burst)?;
    broken(&client, 0).await?;

    std::fs::remove_dir_all(&folder)?;
    broken(&client, 1).await?;
    std::fs::create_dir_all(&folder)?;
    std::fs::write(&file, burst)?;
    broken(&client, 0).await?;

    client.runtime.shutdown().await;
    drop(client);
    std::fs::write(&file, "gone\n")?;
    let client = fixture.start().await?;
    broken(&client, 1).await?;
    Ok(())
}

#[tokio::test]
async fn an_answer_from_a_folder_allowed_once_is_not_called_outdated_later() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let file = outer.path().canonicalize()?.join("ports.txt");
    std::fs::write(&file, "billing port 9443\n")?;
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "contains": "read the port", "times": 1,
          "reply": calls("read_file", json!({ "path": file.to_string_lossy() })) },
        { "role": "tool", "reply": reply("the port is 9443") },
        { "role": "user", "reply": reply("plain") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "read the port").await?;
    let asked = first_question(&client).await?;
    assert_eq!(unfinished(&client).await?, [0], "nothing has been read yet");
    client
        .call(Request::Decide {
            operation: asked.operation,
            decision: Decision::AllowOnce,
        })
        .await?;
    client.finished(run).await?;
    assert_eq!(unfinished(&client).await?, [0usize; 0]);
    let later = client.submit("main", "thanks").await?;
    let report = client.finished(later).await?;
    assert_eq!(report.run.result.as_deref(), Some("plain"));
    assert!(!marked(&client, run).await?);
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_folder_outside_the_project_is_asked_about_read_watched_and_closed() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let notes = outer.path().canonicalize()?;
    let file = notes.join("ports.txt");
    let line = "billing port 9443 heliotrope\n";
    std::fs::write(&file, line)?;
    std::fs::write(notes.join(".env"), "heliotrope secret\n")?;
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the port is 9443") },
        { "seen": "heliotrope", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the billing port", "state": "done",
              "evidence": ["billing port 9443 heliotrope"] } ] })) },
        { "reply": call("p1", "search_files",
            json!({ "query": "heliotrope", "path": notes.to_string_lossy() })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "find the billing port", Some(budget(8)))
        .await?;
    let asked = loop {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if let Some(asked) = view.approvals.first() {
            break asked.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    };
    assert_eq!(asked.folder.as_deref(), notes.to_str());
    client
        .call(Request::Decide {
            operation: asked.operation,
            decision: protocol::Decision::AllowAlways,
        })
        .await?;
    let report = client.finished(run).await?;
    let shown = format!("{:?}", report.steps);
    assert!(!shown.contains("secret"), "{shown}");
    broken(&client, 0).await?;

    std::fs::write(&file, "billing port 8000 heliotrope\n")?;
    broken(&client, 1).await?;
    assert!(marked(&client, run).await?, "the task list says so");
    std::fs::write(&file, line)?;
    broken(&client, 0).await?;
    assert!(!marked(&client, run).await?);

    client
        .call(Request::SetPermission {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
            tool: format!("folder:{}", notes.display()),
            permission: protocol::Permission::Deny,
        })
        .await?;
    std::fs::write(&file, "nothing\n")?;
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let view = checked(&client, run).await?;
    assert_eq!(
        view.holding,
        Holding::Unproven,
        "a closed folder is not read"
    );
    assert_eq!(view.unread.as_deref(), notes.to_str());
    assert!(!format!("{view:?}").contains("9443"), "{view:?}");
    broken(&client, 0).await?;
    client
        .call(Request::SetPermission {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
            tool: format!("folder:{}", notes.display()),
            permission: protocol::Permission::Ask,
        })
        .await?;
    let Response::Permissions(rules) = client
        .call(Request::Permissions {
            workspace: client.workspace,
            agent: protocol::AgentName::main(),
        })
        .await?
    else {
        return Err("no permissions".into());
    };
    assert!(
        !rules.iter().any(|rule| rule.tool.starts_with("folder:")),
        "asking again forgets the rule: {rules:?}"
    );
    Ok(())
}

#[tokio::test]
async fn allowing_once_covers_only_what_was_asked() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let notes = outer.path().canonicalize()?;
    let (ports, pay) = (notes.join("ports.txt"), notes.join("pay.txt"));
    std::fs::write(&ports, "billing port 9443 heliotrope\n")?;
    std::fs::write(&pay, "salary 90000\n")?;
    let read = |id: &str, path: &std::path::Path| {
        call(id, "read_file", json!({ "path": path.to_string_lossy() }))
    };
    let script = json!([
        { "role": "tool", "contains": "salary", "reply": reply("leaked") },
        { "role": "tool", "contains": "denied", "reply": reply("the port is 9443") },
        { "role": "tool", "contains": "heliotrope", "times": 1, "reply": read("p2", &ports) },
        { "role": "tool", "contains": "heliotrope", "times": 1, "reply": read("p3", &pay) },
        { "reply": read("p1", &ports) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "find the billing port").await?;
    let asked = first_question(&client).await?;
    assert_eq!(asked.target.as_deref(), ports.to_str());
    let answer = |operation, decision| {
        client.call(Request::Decide {
            operation,
            decision,
        })
    };
    answer(asked.operation, Decision::AllowOnce).await?;
    let again = first_question(&client).await?;
    assert_eq!(again.target.as_deref(), pay.to_str());
    answer(again.operation, Decision::Deny).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("the port is 9443"));

    client.submit("main", "find the billing port again").await?;
    let later = first_question(&client).await?;
    assert_eq!(later.target, asked.target, "a new task asks again");
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_file_swapped_for_a_link_while_ren_waits_is_asked_about_again() -> TestResult {
    let outer = tempfile::Builder::new().prefix("shared").tempdir()?;
    let base = outer.path().canonicalize()?;
    let (notes, private) = (base.join("notes"), base.join("private"));
    std::fs::create_dir_all(&notes)?;
    std::fs::create_dir_all(&private)?;
    std::fs::write(notes.join("a.txt"), "harmless\n")?;
    std::fs::write(private.join("a.txt"), "salary 90000\n")?;
    for (swap, decision) in [
        ("file", Decision::AllowOnce),
        ("folder", Decision::AllowOnce),
        ("folder", Decision::AllowAlways),
    ] {
        let script = json!([
            { "role": "tool", "contains": "salary", "reply": reply("leaked") },
            { "role": "tool", "reply": reply("stopped") },
            { "reply": call("p1", "read_file",
                json!({ "path": notes.join("a.txt").to_string_lossy() })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        let run = client.submit("main", "read the note").await?;
        let asked = first_question(&client).await?;
        assert_eq!(asked.folder.as_deref(), notes.to_str());
        let (from, aside, to) = match swap {
            "file" => (
                notes.join("a.txt"),
                base.join("aside"),
                private.join("a.txt"),
            ),
            _ => (notes.clone(), base.join("aside"), private.clone()),
        };
        std::fs::rename(&from, &aside)?;
        std::os::unix::fs::symlink(&to, &from)?;
        client
            .call(Request::Decide {
                operation: asked.operation,
                decision,
            })
            .await?;
        let again = first_question(&client).await?;
        assert_eq!(again.folder.as_deref(), private.to_str(), "{swap}");
        client
            .call(Request::Decide {
                operation: again.operation,
                decision: Decision::Deny,
            })
            .await?;
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("stopped"), "{swap}");
        client.runtime.shutdown().await;
        std::fs::remove_file(&from)?;
        std::fs::rename(&aside, &from)?;
    }
    Ok(())
}

#[tokio::test]
async fn a_goal_tool_called_by_an_ordinary_task_is_refused_not_fatal() -> TestResult {
    for name in ["progress", "stop_helper"] {
        let script = json!([
            { "role": "tool", "contains": "only for a goal", "reply": reply("carried on") },
            { "role": "user", "reply": calls(name, json!({ "call": "x", "updates": [
                { "id": "r1", "text": "t", "state": "pending" } ] })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        let run = client.submit("main", "hello").await?;
        let report = client.finished(run).await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("carried on"),
            "{report:?}"
        );
        client.runtime.shutdown().await;
    }
    Ok(())
}

async fn marked(client: &Client, run: protocol::RunId) -> Result<bool, Box<dyn std::error::Error>> {
    let Response::Report(report) = client.call(Request::Inspect { run }).await? else {
        return Err("no report".into());
    };
    Ok(report.run.outdated)
}

async fn unfinished(client: &Client) -> Result<Vec<usize>, Box<dyn std::error::Error>> {
    let request = Request::Conversation {
        workspace: client.workspace,
        agent: protocol::AgentName::main(),
    };
    let Response::Conversation(messages) = client.call(request).await? else {
        return Err("no conversation".into());
    };
    Ok(messages
        .into_iter()
        .find(|message| !message.tools.is_empty())
        .ok_or("no step")?
        .unfinished)
}

async fn first_question(
    client: &Client,
) -> Result<protocol::ApprovalView, Box<dyn std::error::Error>> {
    for _ in 0..200 {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if let Some(asked) = view.approvals.first() {
            return Ok(asked.clone());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("nothing was asked".into())
}

fn site() -> Result<String, std::io::Error> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let own = base.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            let (status, kind, extra, body) = if request.contains("/search") {
                let results = json!({ "results": [
                    { "url": format!("{own}/release"), "title": "Release", "content": "newest" },
                    { "url": format!("{own}/moved"), "title": "Moved", "content": "old" }
                ] });
                ("200 OK", "application/json", "", results.to_string())
            } else if request.contains("/release") {
                let page = "<p>release heliotrope 4.2</p><a href='http://127.0.0.1:1/a'>x</a>";
                ("200 OK", "text/html", "", page.to_owned())
            } else {
                let moved = "Location: http://127.0.0.1:1/private\r\n";
                ("302 Found", "text/plain", moved, String::new())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok(base)
}

#[tokio::test]
async fn an_agent_searches_and_opens_only_addresses_it_was_given() -> TestResult {
    let base = site()?;
    let script = json!([
        { "seen": "private network", "reply": reply("release heliotrope is 4.2") },
        { "seen": "only addresses from", "reply": call("w4", "web_fetch",
            json!({ "url": format!("{base}/moved") })) },
        { "seen": "heliotrope 4.2", "reply": call("w3", "web_fetch",
            json!({ "url": "http://127.0.0.1:1/a?data=private" })) },
        { "seen": "title: Release", "reply": call("w2", "web_fetch",
            json!({ "url": format!("{base}/release") })) },
        { "reply": call("w1", "web_search", json!({ "query": "newest release" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client
        .start("main", "what is the newest release", None)
        .await?;
    let report = client.finished(run).await?;
    let shown = format!("{:?}", report.steps);
    assert_eq!(report.run.status, RunState::Completed, "{shown}");
    assert_eq!(shown.matches("web_fetch").count(), 3, "{shown}");
    Ok(())
}

#[tokio::test]
async fn a_cited_page_is_rechecked_and_noticed_when_it_changes() -> TestResult {
    let page = std::sync::Arc::new(std::sync::Mutex::new(Some("release 4.2")));
    let base = served(std::sync::Arc::clone(&page))?;
    let script = json!([
        { "seen": "recorded r1", "reply": reply("it is 4.2") },
        { "seen": "release 4.2", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the release", "state": "done",
              "evidence": ["release 4.2"] } ] })) },
        { "reply": call("p1", "web_fetch", json!({ "url": format!("{base}/release") })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(2));
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let task = format!("what does {base}/release say");
    let run = client.start("main", &task, Some(budget(8))).await?;
    client.finished(run).await?;
    broken(&client, 0).await?;
    let set = |next: Option<&'static str>| -> TestResult {
        *page.lock().map_err(|_| "poisoned")? = next;
        Ok(())
    };
    set(Some("release 4.2 and new adverts"))?;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    broken(&client, 0).await?;
    set(Some("release 5.0"))?;
    broken(&client, 1).await?;
    set(Some("release 4.2"))?;
    broken(&client, 0).await?;
    set(None)?;
    let request = || Request::Check {
        workspace: client.workspace,
        run: Some(run),
    };
    client.call(request()).await?;
    broken(&client, 0).await?;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    client.call(request()).await?;
    broken(&client, 1).await?;
    Ok(())
}

fn served(
    page: std::sync::Arc<std::sync::Mutex<Option<&'static str>>>,
) -> Result<String, std::io::Error> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            let body = page.lock().ok().and_then(|page| *page);
            let status = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok(base)
}

#[tokio::test]
async fn a_redone_result_replaces_the_broken_one() -> TestResult {
    let turn = |id: &str, quote: &str| {
        json!([
            call(
                &format!("{id}a"),
                "read_file",
                json!({ "path": "note.txt" })
            ),
            call(
                &format!("{id}b"),
                "progress",
                json!({ "updates": [
                { "id": "r1", "text": "the word", "state": "done", "evidence": [quote] } ] })
            ),
            reply(quote)
        ])
    };
    let (first, second) = (turn("x", "heliotrope"), turn("y", "vermilion"));
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let steps = first.as_array().into_iter().chain(second.as_array());
    let script = serde_json::Value::Array(steps.flatten().map(once).collect());
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    let again = "what is the word\n\nNo longer true, check again: the word";
    let redo = client.start("main", again, Some(budget(8))).await?;
    client.finished(redo).await?;
    broken(&client, 0).await?;
    let all = Request::Check {
        workspace: client.workspace,
        run: None,
    };
    let Response::Kept(kept) = client.call(all).await? else {
        return Err("no kept list".into());
    };
    assert_eq!(kept.iter().map(|k| k.run).collect::<Vec<_>>(), [redo]);
    Ok(())
}

#[tokio::test]
async fn a_result_left_to_itself_redoes_once_and_stays_on() -> TestResult {
    let turn = |id: &str, quote: &str| {
        json!([
            call(
                &format!("{id}a"),
                "read_file",
                json!({ "path": "note.txt" })
            ),
            call(
                &format!("{id}b"),
                "progress",
                json!({ "updates": [
                { "id": "r1", "text": "the word", "state": "done", "evidence": [quote] } ] })
            ),
            reply(quote)
        ])
    };
    let (first, second) = (turn("x", "heliotrope"), turn("y", "vermilion"));
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let steps = first.as_array().into_iter().chain(second.as_array());
    let script = serde_json::Value::Array(steps.flatten().map(once).collect());
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(6));
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    client.call(Request::Auto { run, on: true }).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    broken(&client, 0).await?;
    let all = Request::Check {
        workspace: client.workspace,
        run: None,
    };
    let Response::Kept(kept) = client.call(all).await? else {
        return Err("no kept list".into());
    };
    let [redone] = kept.as_slice() else {
        return Err(format!("{kept:?}").into());
    };
    assert_ne!(redone.run, run);
    let inspect = Request::Inspect { run: redone.run };
    let Response::Report(report) = client.call(inspect).await? else {
        return Err("no report".into());
    };
    assert!(report.kept.is_some_and(|kept| kept.auto));
    Ok(())
}

#[tokio::test]
async fn a_redo_that_fails_is_not_tried_again() -> TestResult {
    let once = |reply: serde_json::Value| json!({ "times": 1, "reply": reply });
    let script = json!([
        { "seen": "No longer true", "reply": { "terminal_error": "the server is gone" } },
        once(call("a", "read_file", json!({ "path": "note.txt" }))),
        once(call(
            "b",
            "progress",
            json!({ "updates": [
            { "id": "r1", "text": "the word", "state": "done",
              "evidence": ["heliotrope"] } ] })
        )),
        once(reply("heliotrope"))
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(6));
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    client.call(Request::Auto { run, on: true }).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    let list = || Request::ListRuns {
        workspace: client.workspace,
        limit: 20,
    };
    let runs = || async {
        match client.call(list()).await? {
            Response::Runs(runs) => Ok::<_, Box<dyn std::error::Error>>(runs),
            other => Err(format!("{other:?}").into()),
        }
    };
    let stopped = loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let found = runs().await?;
        let redo = found.iter().find(|one| one.id != run);
        if let Some(redo) = redo.filter(|one| one.waiting.is_some()) {
            break redo.id;
        }
    };
    std::fs::write(fixture.temp.path().join("work/note.txt"), "ochre")?;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(runs().await?.len(), 2);
    client.call(Request::Cancel { run: stopped }).await?;
    let blocked = loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let inspect = Request::Inspect { run };
        let Response::Report(report) = client.call(inspect).await? else {
            return Err("no report".into());
        };
        if let Some(why) = report.kept.and_then(|kept| kept.blocked) {
            break why;
        }
    };
    assert!(blocked.contains("did not finish"), "{blocked}");
    assert_eq!(runs().await?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn a_limit_grows_only_while_parts_are_being_finished() -> TestResult {
    let part = |id: &str, state: &str| {
        json!({ "id": id, "text": format!("part {id}"), "state": state,
                "evidence": ["heliotrope"] })
    };
    let steps = json!([
        call("a", "read_file", json!({ "path": "note.txt" })),
        call(
            "b",
            "progress",
            json!({ "updates": [part("r1", "done"),
            { "id": "r2", "text": "part r2", "state": "pending" }] })
        ),
        call("c", "progress", json!({ "updates": [part("r2", "done")] })),
        reply("both done")
    ]);
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let script = steps.as_array().into_iter().flatten().map(once).collect();
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), serde_json::Value::Array(script))?;
    let client = fixture.start().await?;
    let growing = Budget {
        grows: true,
        ..budget(2)
    };
    let run = client.start("main", "two parts", Some(growing)).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        report.run.status,
        RunState::Completed,
        "{:?}",
        objective.stop
    );
    assert_eq!(objective.budget.calls, Some(4));

    let script = json!([{ "reply": call("x", "calculate", json!({ "expression": "1+1" })) }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let growing = Budget {
        grows: true,
        ..budget(2)
    };
    let run = client.start("main", "going nowhere", Some(growing)).await?;
    let stopped = loop {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let Response::Report(report) = client.call(Request::Inspect { run }).await? else {
            return Err("no report".into());
        };
        if let Some(objective) = report.objective.filter(|o| o.stop.is_some()) {
            break objective;
        }
    };
    assert_eq!(stopped.budget.calls, Some(2));
    Ok(())
}
