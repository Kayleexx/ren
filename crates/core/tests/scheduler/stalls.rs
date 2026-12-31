use super::*;

fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn once(mut rule: serde_json::Value) -> serde_json::Value {
    rule["times"] = json!(1);
    rule
}

pub(super) fn budget() -> Budget {
    Budget {
        tokens: 10_000_000,
        calls: Some(80),
        active_secs: 3600,
        deadline: None,
        helpers: 2,
        review: false,
        grows: false,
    }
}

pub(super) fn stopped(report: &RunReport) -> bool {
    report.objective.as_ref().is_some_and(|o| o.stop.is_some())
        || matches!(
            report.run.status,
            RunState::Completed | RunState::Failed | RunState::Cancelled
        )
}

#[tokio::test]
async fn failures_between_useful_steps_do_not_add_up_to_a_stop() -> TestResult {
    let mut script = Vec::new();
    for k in 0..9 {
        script.push(once(json!({ "reply": call(&format!("bad{k}"), "read_file", json!({ "path": format!("missing{k}.txt") })) })));
        script.push(once(json!({ "reply": call(&format!("good{k}"), "read_file", json!({ "path": format!("p{k}.txt") })) })));
    }
    script.push(json!({ "reply": reply("all nine pages read") }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(script))?;
    for k in 0..9 {
        std::fs::write(
            fixture.temp.path().join(format!("work/p{k}.txt")),
            format!("page {k}"),
        )?;
    }
    let client = fixture.start().await?;
    let run = client.start("main", "read it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all nine pages read"),
        "{:?}",
        report.objective.map(|o| o.stop_detail)
    );
    Ok(())
}

#[tokio::test]
async fn a_stalled_job_ends_with_the_reason_and_continuing_picks_it_up() -> TestResult {
    let script = json!([
        { "seen": "cobalt", "reply": reply("cobalt") },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed, "{report:?}");
    std::fs::write(fixture.temp.path().join("work/note.txt"), "cobalt")?;
    let report = client.finished(client.carried_on(run).await?).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("cobalt"),
        "{:?}",
        report.objective.map(|o| o.stop_detail)
    );
    Ok(())
}

#[tokio::test]
async fn a_stalled_helper_is_reported_and_does_not_stop_the_objective() -> TestResult {
    let script = json!([
        { "seen": "@sora did not finish", "reply": reply("done without sora") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "Budget used", "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "loop" })) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("done without sora"),
        "{:?}",
        report.objective.map(|o| o.stop_detail)
    );
    Ok(())
}

#[tokio::test]
async fn a_reply_cut_by_the_output_limit_is_asked_for_in_smaller_steps() -> TestResult {
    let cut = json!({ "response": { "content": "a very long", "finish_reason": "length",
        "usage": { "input_tokens": 100, "output_tokens": 50 } } });
    let script = json!([
        { "contains": "cut off", "reply": reply("short answer") },
        { "reply": cut }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "explain", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("short answer"),
        "{:?}",
        report.run.error
    );
    Ok(())
}

#[tokio::test]
async fn replies_that_stay_empty_end_the_task_instead_of_being_asked_for_forever() -> TestResult {
    let script = json!([
        { "contains": "once", "times": 1, "reply": reply("") },
        { "contains": "once", "reply": reply("then an answer") },
        { "reply": reply("") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "once").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("then an answer"));

    let run = client.submit("main", "always").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    let error = report.run.error.unwrap_or_default();
    assert!(error.contains("empty response"), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_coordinator_with_nothing_new_to_do_waits_for_its_helpers() -> TestResult {
    let script = json!([
        { "seen": "Report from @sora", "reply": reply("sora says cobalt") },
        { "contains": "Budget used", "seen": "assigned to @sora",
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "contains": "Budget used", "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "name a metal" })) },
        { "delay_ms": 1500, "reply": reply("cobalt") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("sora says cobalt"),
        "{:?}",
        report.objective.map(|o| o.stop_detail)
    );
    Ok(())
}

#[tokio::test]
async fn work_a_helper_is_already_doing_is_not_assigned_again() -> TestResult {
    let script = json!([
        { "seen": "Report from @sora", "reply": reply("sora says cobalt") },
        { "seen": "is already working on exactly this", "reply": reply("waiting") },
        { "seen": "assigned to @sora",
          "reply": call("d2", "delegate", json!({ "agent": "sora", "task": "Name  a metal" })) },
        { "contains": "Budget used", "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "name a metal" })) },
        { "delay_ms": 800, "reply": reply("cobalt") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("sora says cobalt"));
    assert_eq!(report.objective.map(|o| o.helpers.len()), Some(1));
    Ok(())
}

#[tokio::test]
async fn no_report_is_lost_when_helpers_finish_while_the_coordinator_answers() -> TestResult {
    let names = ["sora", "mori", "yuki", "hana"];
    let assign: Vec<serde_json::Value> = names
        .iter()
        .map(|name| {
            json!({ "id": name, "name": "delegate",
            "arguments": { "agent": name, "task": format!("part of {name}") } })
        })
        .collect();
    let mut script = vec![
        json!({ "contains": "Helpers still working", "reply": reply("waiting") }),
        json!({ "contains": "Budget used", "seen": "Report from @", "reply": reply("all four reported") }),
        json!({ "contains": "Budget used", "reply": { "response": {
            "finish_reason": "tool_calls", "tool_calls": assign } } }),
    ];
    for (k, name) in names.iter().enumerate() {
        script.push(json!({ "contains": format!("part of {name}"),
            "delay_ms": 300 + 250 * k, "reply": reply("done") }));
    }
    let fixture = Fixture::new(Machine::with(8, 16 * GIB), json!(script))?;
    let client = fixture.start().await?;
    for name in names {
        client.agent(name).await?;
    }
    client.allow_delegation("main").await?;
    let mut allowed = budget();
    allowed.helpers = 4;
    let run = client.start("main", "coordinate", Some(allowed)).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("all four reported"));
    Ok(())
}

#[tokio::test]
async fn reports_that_arrive_close_together_cost_the_coordinator_one_turn() -> TestResult {
    let names = ["sora", "mori", "yuki"];
    let assign: Vec<serde_json::Value> = names
        .iter()
        .map(|name| {
            json!({ "id": name, "name": "delegate",
            "arguments": { "agent": name, "task": format!("part of {name}") } })
        })
        .collect();
    let mut script = vec![
        json!({ "contains": "Budget used", "seen": "Report from @yuki", "reply": reply("all reported") }),
        json!({ "contains": "Helpers still working", "reply": reply("waiting") }),
        json!({ "contains": "Budget used", "reply": { "response": {
            "finish_reason": "tool_calls", "tool_calls": assign } } }),
    ];
    for (k, name) in names.iter().enumerate() {
        script.push(json!({ "contains": format!("part of {name}"),
            "delay_ms": 400 + 400 * k, "reply": reply("done") }));
    }
    let fixture = Fixture::new(Machine::with(8, 16 * GIB), json!(script))?;
    let client = fixture.start().await?;
    for name in names {
        client.agent(name).await?;
    }
    client.allow_delegation("main").await?;
    let mut allowed = budget();
    allowed.helpers = 3;
    let started = Instant::now();
    let run = client.start("main", "coordinate", Some(allowed)).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("all reported"));
    assert!(started.elapsed() < Duration::from_secs(8));
    let turns = report.steps.iter().filter(|s| s.label == "model call");
    assert_eq!(turns.count(), 3, "assign, wait, answer");
    Ok(())
}

#[tokio::test]
async fn an_objective_waits_for_a_busy_model_server_without_spending_its_calls() -> TestResult {
    let script = json!([
        { "times": 5, "reply": { "transient_error": "at capacity" } },
        { "reply": reply("finished") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut few = budget();
    few.calls = Some(2);
    let run = client.start("main", "keep going", Some(few)).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished"));
    assert_eq!(report.objective.map(|o| o.spent.calls), Some(1));
    Ok(())
}

#[tokio::test]
async fn a_pending_requirement_says_when_its_file_was_already_read() -> TestResult {
    let script = json!([
        { "contains": "r1 [pending, read in c1]", "reply": call("p2", "progress",
            json!({ "updates": [{ "id": "r1", "state": "done", "evidence": ["c1"] }] })) },
        { "contains": "r1 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [done", "reply": reply("settled") },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "the word in `note.txt`." }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("settled"));
    Ok(())
}

#[tokio::test]
async fn fetching_shortened_results_once_more_is_not_going_in_circles() -> TestResult {
    let order = (0..10).chain(0..6);
    let mut script: Vec<serde_json::Value> = order
        .enumerate()
        .map(|(n, k)| {
            let path = format!("p{k}.txt");
            once(json!({ "reply": call(&format!("c{n}"), "read_file", json!({ "path": path })) }))
        })
        .collect();
    script.push(json!({ "reply": reply("compared them all") }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(script))?;
    for k in 0..10 {
        let text = format!("page {k}\n{}", "filler words on a line\n".repeat(120));
        std::fs::write(fixture.temp.path().join(format!("work/p{k}.txt")), text)?;
    }
    let client = fixture.start().await?;
    let run = client.start("main", "compare", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    let detail = report.objective.map(|o| o.stop_detail);
    assert_eq!(
        report.run.result.as_deref(),
        Some("compared them all"),
        "{detail:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_long_list_of_settled_requirements_is_kept_short_with_what_was_found() -> TestResult {
    let all = |state: &str| {
        let updates: Vec<serde_json::Value> = (0..20)
            .map(|k| {
                let mut update = json!({ "id": format!("r{k}"), "state": state,
                    "text": format!("the long description of requirement number {k}") });
                if state == "done" {
                    update["evidence"] = json!(["c1"]);
                    update["note"] = json!(format!("found {k}"));
                }
                update
            })
            .collect();
        json!({ "updates": updates })
    };
    let script = json!([
        { "contains": "Done with evidence: r0 found 0; r1 found 1;", "reply": reply("short") },
        { "contains": "r0 [pending]", "seen": "heliotrope", "reply": call("p2", "progress", all("done")) },
        { "contains": "r0 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress", all("pending")) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find them", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("short"));
    Ok(())
}

#[tokio::test]
async fn a_failed_check_says_what_was_wrong_and_a_correction_is_accepted() -> TestResult {
    let settle = |id: &str, word: &str, check: bool| {
        let mut update = json!({ "id": "r1", "state": "done", "evidence": ["c1"], "note": word });
        if check {
            update["check"] = json!({ "path": "note.txt", "contains": word });
        }
        call(id, "progress", json!({ "updates": [update] }))
    };
    let script = json!([
        { "contains": "r1 [done, evidenced] the word (heliotrope)", "reply": reply("heliotrope") },
        { "seen": "give a new `check`", "reply": settle("p4", "heliotrope", true) },
        { "contains": "it is not true that note.txt contains \"violet\"",
          "reply": settle("p3", "heliotrope", false) },
        { "contains": "r1 [done, evidenced] the word (violet)", "reply": reply("violet") },
        { "contains": "r1 [pending", "seen": "heliotrope", "reply": settle("p2", "violet", true) },
        { "contains": "r1 [pending", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "the word" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("heliotrope"),
        "{:?}",
        report.objective
    );
    let settled = report
        .objective
        .ok_or("no objective")?
        .requirements
        .remove(0);
    assert_eq!(settled.support, Some(Support::Found));
    let note = settled.note.unwrap_or_default();
    assert!(note.contains("violet"), "{note}");
    Ok(())
}

#[tokio::test]
async fn an_objective_cannot_finish_on_evidence_whose_permission_was_withdrawn() -> TestResult {
    let script = json!([
        { "contains": "r1 [done, evidenced]", "reply": calls("delegate", json!({ "agent": "sora", "task": "x" })) },
        { "contains": "r1 [pending", "seen": "heliotrope", "reply": call("p2", "progress",
            json!({ "updates": [{ "id": "r1", "state": "done", "evidence": ["c1"] }] })) },
        { "contains": "r1 [pending", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [done, no evidence", "reply": reply("cannot show it") },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "the word" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Ask).await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let support = |r: &RunReport| {
        r.objective
            .as_ref()
            .and_then(|o| o.requirements.first().and_then(|q| q.support))
    };
    let report = client.until(run, |r| !r.approvals.is_empty()).await?;
    assert_eq!(support(&report), Some(Support::Evidenced));
    client.permit("main", "read_file", Permission::Deny).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(
        report
            .run
            .error
            .is_some_and(|e| e.contains("read_file was withdrawn"))
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_call_never_borrows_the_success_of_a_later_call_with_the_same_id() -> TestResult {
    let script = json!([
        { "contains": "r1 [done, evidenced]", "reply": reply("wrongly accepted") },
        { "seen": "not usable as evidence: c1", "reply": reply("cannot show it") },
        { "contains": "r1 [pending", "seen": "heliotrope", "reply": call("p2", "progress",
            json!({ "updates": [{ "id": "r1", "state": "done", "evidence": ["c1"] }] })) },
        { "contains": "r1 [pending", "role": "user", "seen": "error:", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [pending", "reply": call("c1", "read_file", json!({ "path": "gone.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "what gone.txt says" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_ne!(report.run.result.as_deref(), Some("wrongly accepted"));
    let requirement = &report.objective.ok_or("no objective")?.requirements[0];
    assert_eq!(requirement.state, RequirementState::Pending);
    Ok(())
}

#[tokio::test]
async fn a_helper_report_stops_counting_when_its_helper_loses_the_permission_behind_it()
-> TestResult {
    let script = json!([
        { "contains": "what was cited no longer counts", "reply": call("p3", "progress",
            json!({ "updates": [{ "id": "r1", "state": "blocked", "note": "not allowed" }] })) },
        { "contains": "r1 [done, evidenced]", "seen": "denied", "reply": reply("wrongly accepted") },
        { "contains": "look inside", "reply": call("h1", "read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "contains": "heliotrope", "reply": reply("inside: heliotrope") },
        { "contains": "r1 [done, evidenced]", "reply": calls("delegate", json!({ "agent": "sora", "task": "x" })) },
        { "contains": "r1 [pending", "seen": "inside: heliotrope", "reply": call("p2", "progress",
            json!({ "updates": [{ "id": "r1", "state": "done", "evidence": ["h1", "d1"] }] })) },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "r1 [pending", "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "look inside" })) },
        { "contains": "r1 [blocked", "reply": reply("no longer proven") },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "the word" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Ask).await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let first = client.until(run, |r| !r.approvals.is_empty()).await?;
    let operation = first.approvals[0].operation;
    client
        .call(Request::Decide {
            operation,
            decision: Decision::AllowOnce,
        })
        .await?;
    let settled = |r: &RunReport| {
        r.objective
            .as_ref()
            .and_then(|o| o.requirements.first().and_then(|q| q.support))
    };
    let asked = |r: &RunReport| {
        r.approvals
            .iter()
            .map(|a| a.operation)
            .find(|o| *o != operation)
    };
    let report = client
        .until(run, |r| {
            settled(r) == Some(Support::Evidenced) && asked(r).is_some()
        })
        .await?;
    client.permit("sora", "read_file", Permission::Deny).await?;
    let operation = asked(&report).ok_or("nothing asked")?;
    client
        .call(Request::Decide {
            operation,
            decision: Decision::Deny,
        })
        .await?;
    let report = client.until(run, stopped).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_ne!(report.run.result.as_deref(), Some("wrongly accepted"));
    let requirement = &objective.requirements[0];
    assert_eq!(
        (requirement.state, requirement.support),
        (RequirementState::Blocked, None)
    );
    assert_eq!(report.run.result.as_deref(), Some("no longer proven"));
    Ok(())
}

#[tokio::test]
async fn done_needs_something_that_shows_it() -> TestResult {
    let update = |id: &str, more: serde_json::Value| {
        let mut update = json!({ "id": id, "state": "done" });
        if let (Some(update), Some(more)) = (update.as_object_mut(), more.as_object()) {
            update.extend(more.clone());
        }
        update
    };
    let script = json!([
        { "contains": "r1 [done, evidenced]", "seen": "nothing shows it is done", "reply": reply("three settled") },
        { "contains": "r2 [pending]", "seen": "nothing shows it is done", "reply": call("p3", "progress", json!({ "updates": [
            update("r1", json!({ "note": "heliotrope" })),
            update("r2", json!({ "evidence": ["none"], "note": "a matter of taste" })),
            update("r3", json!({ "evidence": ["c1"] })) ] })) },
        { "seen": "heliotrope", "reply": call("p2", "progress", json!({ "updates": [
            update("r1", json!({ "note": "violet" })), update("r2", json!({})),
            update("r3", json!({ "evidence": ["c999"] })) ] })) },
        { "contains": "r1 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress", json!({ "updates": [
            { "id": "r1", "state": "pending", "text": "the word in note.txt" },
            { "id": "r2", "state": "pending", "text": "say whether it is a nice word" },
            { "id": "r3", "state": "pending", "text": "read the note" } ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("three settled"),
        "{report:?}"
    );
    let objective = report.objective.ok_or("no objective")?;
    let support: Vec<_> = objective
        .requirements
        .iter()
        .filter_map(|r| r.support)
        .collect();
    assert_eq!(support, [Support::Current, Support::Current]);
    assert_eq!(
        objective.requirements[0].evidence,
        ["c1"],
        "linked because the note is in it"
    );
    assert_eq!(
        objective.shortfall().as_deref(),
        Some("finished in part: 1 not checked of 3")
    );
    Ok(())
}

#[tokio::test]
async fn odd_usage_and_repeated_call_ids_cost_neither_the_answer_nor_the_budget() -> TestResult {
    let twice = json!([
        { "id": "x", "name": "read_file", "arguments": { "path": "note.txt" } },
        { "id": "x", "name": "list_files", "arguments": { "path": "." } }
    ]);
    let script = json!([
        { "seen": "heliotrope", "reply": { "response": { "content": "both read", "finish_reason": "stop",
            "usage": { "input_tokens": 1_000_000_000_000_u64, "output_tokens": 5 } } } },
        { "reply": { "response": { "finish_reason": "tool_calls", "tool_calls": twice } } }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "look").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("both read"));
    assert!(
        report.steps.iter().all(|s| s.status != "failed"),
        "{:?}",
        report.steps
    );
    assert_eq!(report.spent.model_calls, 2);
    assert_eq!(
        report.spent.unreported_calls, 2,
        "an impossible figure is not believed"
    );
    Ok(())
}

#[tokio::test]
async fn a_question_is_answered_with_no_list_to_read() -> TestResult {
    let fixture = Fixture::new(
        Machine::with(4, 8 * GIB),
        json!([{ "reply": reply("8080") }]),
    )?;
    let client = fixture.start().await?;
    let run = client.submit("main", "what port is it").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("8080"), "{report:?}");
    assert!(report.objective.is_none(), "{report:?}");
    assert!(!report.run.unmet && !report.run.unshown, "{report:?}");
    assert_eq!(report.run.kept, None);
    Ok(())
}

#[tokio::test]
async fn a_list_the_agent_was_not_offered_does_not_appear() -> TestResult {
    let listed = json!({ "updates": [{ "id": "r1", "text": "answer", "state": "pending" }] });
    let script = json!([
        { "role": "tool", "reply": reply("8080") },
        { "reply": calls("progress", listed) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "what port is it").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("8080"), "{report:?}");
    assert!(report.objective.is_none(), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_check_left_behind_by_a_change_from_outside_may_be_replaced() -> TestResult {
    let done = |call_id: &str, seen: &str| {
        json!({ "updates": [{ "id": "r1", "state": "done", "evidence": [call_id],
            "check": { "path": "note.txt", "contains": seen } }] })
    };
    let script = json!([
        { "role": "tool", "contains": "only the user can change the check", "reply": reply("refused") },
        { "contains": "what was cited no longer counts",
          "reply": call("p3", "progress", done("c3", "vermilion")) },
        { "contains": "r1 [done", "seen": "vermilion", "reply": reply("shown again") },
        { "contains": "r1 [done", "seen": "denied", "reply": call("c3", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "r1 [done", "reply": calls("delegate", json!({ "agent": "sora", "task": "x" })) },
        { "contains": "r1 [pending", "seen": "heliotrope",
          "reply": call("p2", "progress", done("c1", "heliotrope")) },
        { "contains": "r1 [pending", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "updates": [{ "id": "r1", "state": "pending", "text": "the word" }] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let note = fixture.temp.path().join("work/note.txt");
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Ask).await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let asked = client.until(run, |r| !r.approvals.is_empty()).await?;
    std::fs::write(note, "vermilion")?;
    client
        .call(Request::Decide {
            operation: asked.approvals[0].operation,
            decision: Decision::Deny,
        })
        .await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(report.run.result.as_deref(), Some("shown again"));
    Ok(())
}

#[tokio::test]
async fn a_reply_that_stays_cut_off_gives_no_advice_that_may_not_work() -> TestResult {
    let cut = json!({ "response": { "content": "a very long", "finish_reason": "length",
        "usage": { "input_tokens": 100, "output_tokens": 50 } } });
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!([{ "reply": cut }]))?;
    let client = fixture.start().await?;
    let run = client.start("main", "explain", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    let said = report.run.error.unwrap_or_default();
    assert!(
        said.ends_with("(8192 tokens); ask for smaller steps"),
        "{said}"
    );
    Ok(())
}

#[tokio::test]
async fn a_server_that_refuses_the_bigger_reply_limit_gets_the_old_one_again() -> TestResult {
    let cut = json!({ "response": { "content": "a very long", "finish_reason": "length",
        "usage": { "input_tokens": 100, "output_tokens": 50 } } });
    let script = json!([
        { "times": 1, "reply": cut },
        { "times": 1, "reply": { "terminal_error": "max_tokens is too large" } },
        { "reply": reply("short answer") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "explain", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("short answer"),
        "{:?}",
        report.run.error
    );
    Ok(())
}
