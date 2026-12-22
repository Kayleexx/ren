use super::{
    stalls::{budget, stopped},
    *,
};

fn busy(seconds: u64) -> serde_json::Value {
    json!({ "busy": { "message": "at capacity", "retry_after": seconds } })
}

async fn use_script(client: &Client, fixture: &Fixture, script: serde_json::Value) -> TestResult {
    let path = fixture.temp.path().join("other.json");
    std::fs::write(&path, script.to_string())?;
    client
        .call(Request::Setup {
            root: fixture.temp.path().join("work"),
            model: ModelSettings::Mock { script: path },
            make_default: true,
        })
        .await?;
    Ok(())
}

#[tokio::test]
async fn an_unavailable_server_stops_an_objective_resumably_and_nothing_is_read_twice() -> TestResult
{
    let script = json!([
        { "seen": "heliotrope", "reply": busy(80_000) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Unavailable));
    let detail = objective.stop_detail.unwrap_or_default();
    assert!(detail.starts_with("at capacity; next try in"), "{detail}");
    assert_eq!(
        (objective.spent.uncertain_tokens, objective.spent.calls),
        (0, 1)
    );

    client.runtime.shutdown().await;
    drop(client);
    let answers = json!([{ "seen": "heliotrope", "reply": reply("it is heliotrope") }]);
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    let client = fixture.start().await?;
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("it is heliotrope"));
    let reads = report
        .steps
        .iter()
        .filter(|s| s.label.contains("read_file"))
        .count();
    assert_eq!(
        (reads, report.spent.model_calls),
        (1, 3),
        "{:?}",
        report.steps
    );
    Ok(())
}

#[tokio::test]
async fn an_unavailable_server_holds_neither_a_place_nor_agents_on_another_server() -> TestResult {
    let script = json!([{ "reply": busy(60) }]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut blocked = Vec::new();
    for name in ["main", "a", "b"] {
        if name != "main" {
            client.agent(name).await?;
        }
        blocked.push(client.start(name, "work", Some(budget())).await?);
    }
    client
        .until(blocked[0], |r| r.spent.model_calls > 0)
        .await?;
    client.agent("sora").await?;
    use_script(&client, &fixture, json!([{ "reply": reply("ok") }])).await?;
    let begun = Instant::now();
    let free = client.submit("sora", "a question").await?;
    let report = client.finished(free).await?;
    assert_eq!(report.run.result.as_deref(), Some("ok"));
    assert!(begun.elapsed() < Duration::from_secs(5));

    let mut attempts = 0;
    for run in &blocked {
        let report = client.inspect(*run).await?;
        assert!(!stopped(&report), "waiting is not a stall: {report:?}");
        attempts += report.spent.model_calls;
    }
    assert_eq!(attempts, 1, "the others wait instead of asking too");
    let begun = Instant::now();
    for run in blocked {
        client.call(Request::Cancel { run }).await?;
        client.finished(run).await?;
    }
    assert!(
        begun.elapsed() < Duration::from_secs(5),
        "cancelling a wait is immediate"
    );
    client.all_rest().await
}

#[tokio::test]
async fn a_rejected_request_is_not_retried_and_does_not_hold_up_others() -> TestResult {
    let script = json!([
        { "contains": "bad", "reply": { "terminal_error": "the provider rejected the API key" } },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let bad = client.start("main", "bad", Some(budget())).await?;
    let report = client.until(bad, stopped).await?;
    let detail = report.objective.and_then(|o| o.stop_detail);
    assert_eq!(detail.as_deref(), Some("the provider rejected the API key"));
    assert_eq!(report.spent.model_calls, 1);
    let good = client.submit("sora", "fine").await?;
    let report = client.finished(good).await?;
    assert_eq!(report.run.result.as_deref(), Some("ok"));
    client.all_rest().await
}

#[tokio::test]
async fn replies_that_keep_breaking_off_stop_an_objective_resumably() -> TestResult {
    let script = json!([
        { "reply": { "interrupted": "the response stream was interrupted" } }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "work", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Unavailable));
    assert!(
        objective.spent.uncertain_tokens > 0,
        "their cost stays counted"
    );
    let answers = json!([{ "reply": reply("whole again") }]);
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("whole again"));
    Ok(())
}

#[tokio::test]
async fn runs_leaving_an_outage_and_runs_just_arriving_never_block_each_other() -> TestResult {
    let script = json!([
        { "times": 1, "contains": "early", "reply": busy(1) },
        { "delay_ms": 60, "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for n in 0..4 {
        client.agent(&format!("early{n}")).await?;
        runs.push(
            client
                .start(&format!("early{n}"), "early", Some(budget()))
                .await?,
        );
    }
    for n in 0..30 {
        client.agent(&format!("late{n}")).await?;
        runs.push(client.submit(&format!("late{n}"), "late").await?);
        sleep(Duration::from_millis(100)).await;
    }
    for run in runs {
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("ok"));
    }
    client.all_rest().await
}

#[tokio::test]
async fn waiting_out_an_outage_does_not_use_up_working_time() -> TestResult {
    let script = json!([
        { "times": 1, "reply": busy(4) },
        { "reply": reply("in time") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut short = budget();
    short.active_secs = 2;
    let run = client.start("main", "work", Some(short)).await?;
    let report = client.until(run, stopped).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        (report.run.result.as_deref(), objective.stop),
        (Some("in time"), None)
    );
    assert!(
        objective.spent.active_secs < 2 && objective.spent.wall_secs >= 4,
        "{:?}",
        objective.spent
    );
    Ok(())
}

#[tokio::test]
async fn an_outage_met_by_a_helper_stops_and_resumes_the_whole_objective() -> TestResult {
    let script = json!([
        { "contains": "look inside", "reply": busy(80_000) },
        { "seen": "inside: heliotrope", "reply": reply("all of it") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "reply": calls("delegate", json!({ "agent": "sora", "task": "look inside" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script.clone())?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    let report = client.until(run, stopped).await?;
    let stop = report.objective.as_ref().and_then(|o| o.stop);
    assert_eq!(stop, Some(ObjectiveStop::Unavailable), "{report:?}");
    let before = report.objective.map(|o| (o.helpers.len(), o.spent.calls));
    client.runtime.shutdown().await;
    drop(client);
    let mut answers = script;
    answers[0] = json!({ "contains": "look inside", "reply": reply("inside: heliotrope") });
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    let client = fixture.start().await?;
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client.until(run, stopped).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all of it"),
        "{report:?}"
    );
    let after = report
        .objective
        .map(|o| (o.helpers.len(), o.spent.calls))
        .ok_or("gone")?;
    let before = before.ok_or("gone")?;
    assert_eq!(after.0, before.0, "the helper was resumed, not hired again");
    assert_eq!(after.1, before.1 + 2);
    Ok(())
}
