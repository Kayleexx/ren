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
async fn an_unavailable_server_never_ends_a_job_and_nothing_is_read_twice() -> TestResult {
    let script = json!([
        { "seen": "heliotrope", "reply": json!({ "interrupted": "the reply broke off" }) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "find it").await?;
    client.until(run, |r| r.spent.model_calls >= 5).await?;
    let report = client.inspect(run).await?;
    assert!(
        matches!(report.run.status, RunState::Running | RunState::Waiting),
        "{report:?}"
    );

    client.runtime.shutdown().await;
    drop(client);
    let answers = json!([{ "seen": "heliotrope", "reply": reply("it is heliotrope") }]);
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("it is heliotrope"));
    let reads = report
        .steps
        .iter()
        .filter(|s| s.label.contains("read_file"))
        .count();
    assert_eq!(reads, 1, "{:?}", report.steps);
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
    let report = client.finished(bad).await?;
    assert_eq!(
        report.run.error.as_deref(),
        Some("the provider rejected the API key")
    );
    assert_eq!(report.spent.model_calls, 1);
    let good = client.submit("sora", "fine").await?;
    let report = client.finished(good).await?;
    assert_eq!(report.run.result.as_deref(), Some("ok"));
    client.all_rest().await
}

#[tokio::test]
async fn replies_that_keep_breaking_off_never_end_a_job() -> TestResult {
    let script = json!([
        { "reply": { "interrupted": "the response stream was interrupted" } }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "work", Some(budget())).await?;
    let report = client.until(run, |r| r.spent.model_calls >= 5).await?;
    assert!(report.run.error.is_none(), "{report:?}");
    let objective = report.objective.ok_or("no objective")?;
    assert!(
        objective.spent.uncertain_tokens > 0,
        "their cost stays counted"
    );
    client.runtime.shutdown().await;
    drop(client);
    let answers = json!([{ "reply": reply("whole again") }]);
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("whole again"));
    Ok(())
}

#[tokio::test]
async fn a_call_still_in_progress_is_not_counted_as_cut_off() -> TestResult {
    let script = json!([{ "delay_ms": 60_000, "reply": reply("never") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "work", Some(budget())).await?;
    let spent = |report: &RunReport| report.objective.as_ref().map(|o| o.spent);
    let report = client
        .until(run, |report| spent(report).is_some_and(|s| s.tokens > 0))
        .await?;
    let spent = spent(&report).ok_or("no objective")?;
    assert_eq!(spent.uncertain_tokens, 0, "{spent:?}");
    client.call(Request::Cancel { run }).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert!(
        objective.spent.uncertain_tokens > 0,
        "a cancelled call may still be charged"
    );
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
async fn an_outage_met_by_a_helper_is_waited_out_by_the_whole_job() -> TestResult {
    let script = json!([
        { "contains": "look inside", "reply": json!({ "interrupted": "the reply broke off" }) },
        { "seen": "inside: heliotrope", "reply": reply("all of it") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "reply": calls("delegate", json!({ "agent": "sora", "task": "look inside" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script.clone())?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.start("main", "coordinate", Some(budget())).await?;
    let report = client
        .until(run, |r| {
            r.spent.model_calls >= 7 && r.objective.as_ref().is_some_and(|o| !o.helpers.is_empty())
        })
        .await?;
    assert!(report.run.error.is_none(), "{report:?}");
    let before = report.objective.map(|o| o.helpers.len());
    client.runtime.shutdown().await;
    drop(client);
    let mut answers = script;
    answers[0] = json!({ "contains": "look inside", "reply": reply("inside: heliotrope") });
    std::fs::write(fixture.temp.path().join("script.json"), answers.to_string())?;
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all of it"),
        "{report:?}"
    );
    let after = report.objective.map(|o| o.helpers.len());
    assert_eq!(after, before, "the helper was resumed, not hired again");
    Ok(())
}

#[tokio::test]
async fn a_wait_the_server_asked_for_survives_a_restart() -> TestResult {
    let script = json!([{ "reply": busy(30) }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "work", Some(budget())).await?;
    client.until(run, |r| r.spent.model_calls > 0).await?;
    client.runtime.shutdown().await;
    drop(client);
    let client = fixture.start().await?;
    sleep(Duration::from_secs(2)).await;
    let report = client.inspect(run).await?;
    assert_eq!(report.spent.model_calls, 1, "it asked again too early");
    assert!(!stopped(&report));
    client.call(Request::Cancel { run }).await?;
    client.all_rest().await
}

#[tokio::test]
async fn runs_queued_for_a_full_server_hold_no_place_and_spend_no_working_time() -> TestResult {
    let script = json!([{ "delay_ms": 700, "reply": reply("slow") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for n in 0..6 {
        client.agent(&format!("a{n}")).await?;
        let mut short = budget();
        short.active_secs = 3;
        runs.push(client.start(&format!("a{n}"), "work", Some(short)).await?);
    }
    client.until(runs[5], |r| r.attempts == 1).await?;
    let first = client.inspect(runs[1]).await?;
    assert_eq!(
        first.run.status,
        RunState::Running,
        "claimed although one is being served"
    );
    for run in runs {
        let report = client.until(run, stopped).await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("slow"),
            "{:?}",
            report.objective
        );
        assert!(report.objective.is_some_and(|o| o.spent.active_secs < 3));
    }
    client.all_rest().await
}

#[tokio::test]
async fn a_restart_before_the_server_allows_it_waits_without_asking_again() -> TestResult {
    let script = json!([{ "reply": busy(80_000) }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let mut client = fixture.start().await?;
    let day = Duration::from_secs(24 * 60 * 60);
    client.runtime.gives_up_on_busy_models_after(day);
    let run = client.submit("main", "work").await?;
    client.until(run, |r| r.run.waiting.is_some()).await?;
    for restart in [false, true] {
        if restart {
            client.runtime.shutdown().await;
            drop(client);
            client = fixture.start().await?;
            client.runtime.gives_up_on_busy_models_after(day);
        }
        let report = client.until(run, |r| r.run.waiting.is_some()).await?;
        let waiting = report.run.waiting.unwrap_or_default();
        assert!(
            waiting.starts_with("waiting for the model: at capacity"),
            "{waiting}"
        );
        assert_eq!(report.spent.model_calls, 1);
    }
    client.call(Request::Cancel { run }).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Cancelled);
    Ok(())
}

#[tokio::test]
async fn slow_replies_from_one_server_leave_places_for_another() -> TestResult {
    let script = json!([{ "delay_ms": 4000, "reply": reply("late") }]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let slow = client.submit("main", "work").await?;
    client.until(slow, |r| r.steps.len() == 1).await?;
    client.agent("sora").await?;
    let begun = Instant::now();
    let note = client.submit("sora", "a question").await?;
    client.until(note, |r| r.attempts == 1).await?;
    assert!(
        begun.elapsed() < Duration::from_secs(2),
        "it waited for a place"
    );
    client.finished(slow).await?;
    client.finished(note).await?;
    client.all_rest().await
}

#[derive(Clone, Copy, PartialEq)]
enum Server {
    Hung,
    Dripping,
    SlowToStart,
}

fn serve(how: Server) -> TestResult<String> {
    use std::io::{BufRead, BufReader, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || -> std::io::Result<()> {
                let mut reader = BufReader::new(stream.try_clone()?);
                let mut stream = stream;
                let (mut first, mut length) = (String::new(), 0);
                reader.read_line(&mut first)?;
                loop {
                    let mut line = String::new();
                    if reader.read_line(&mut line)? <= 2 {
                        break;
                    }
                    if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or_default();
                    }
                }
                reader.read_exact(&mut vec![0; length])?;
                if how == Server::Hung {
                    std::thread::sleep(Duration::from_secs(60));
                    return Ok(());
                }
                if first.starts_with("GET") {
                    let body = r#"{"data":[{"id":"m"}]}"#;
                    return write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
                if how == Server::SlowToStart {
                    std::thread::sleep(Duration::from_millis(1500));
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n"
                )?;
                for _ in 0..8 {
                    if how == Server::Dripping {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    writeln!(
                        stream,
                        r#"data: {{"choices":[{{"delta":{{"content":"a"}}}}]}}"#
                    )?;
                }
                writeln!(
                    stream,
                    "data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\ndata: [DONE]"
                )
            });
        }
    });
    Ok(endpoint)
}

async fn asking(how: Server) -> TestResult<(Fixture, Client, RunId)> {
    let fixture = Fixture::new(
        Machine::with(4, 8 * GIB),
        json!([{ "reply": reply("unused") }]),
    )?;
    let client = fixture.start().await?;
    client
        .runtime
        .fail_silent_models_after(Duration::from_millis(600));
    let model = ModelSettings::openai(
        protocol::ModelName::try_from("m".to_owned())?,
        protocol::Endpoint::try_from(serve(how)?)?,
        None,
    );
    client
        .call(Request::Setup {
            root: fixture.temp.path().join("work"),
            model,
            make_default: true,
        })
        .await?;
    let run = client.submit("main", "hello").await?;
    Ok((fixture, client, run))
}

async fn answered_by(how: Server) -> TestResult<(RunReport, Vec<String>, Duration)> {
    let began = Instant::now();
    let (_fixture, client, run) = asking(how).await?;
    let mut live = client.runtime.follow(run).await.map_err(|e| e.message)?;
    let mut waited = Vec::new();
    while let Some(update) = timeout(DEADLINE, live.next()).await? {
        if let protocol::Update::Waiting {
            reason: Some(reason),
        } = update
        {
            waited.push(reason);
        }
    }
    let took = began.elapsed();
    Ok((client.finished(run).await?, waited, took))
}

#[tokio::test]
async fn a_hung_model_server_is_waited_for_and_can_still_be_stopped() -> TestResult {
    let (_fixture, client, run) = asking(Server::Hung).await?;
    let mut live = client.runtime.follow(run).await.map_err(|e| e.message)?;
    let mut waited = Vec::new();
    loop {
        let update = timeout(DEADLINE, live.next()).await?;
        let Some(update) = update else {
            return Err(format!("it ended: {waited:?}").into());
        };
        if let protocol::Update::Waiting {
            reason: Some(reason),
        } = update
        {
            let asked = reason.starts_with("waiting for the model: no reply from the model server");
            waited.push(reason);
            if asked {
                break;
            }
        }
    }
    assert!(waited.iter().any(|w| w == "no reply yet"), "{waited:?}");
    assert!(client.inspect(run).await?.run.error.is_none());
    client.call(Request::Cancel { run }).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Cancelled);
    Ok(())
}

#[tokio::test]
async fn a_model_still_sending_or_still_loading_is_not_cut_off() -> TestResult {
    for how in [Server::Dripping, Server::SlowToStart] {
        let (report, _, took) = answered_by(how).await?;
        assert_eq!(report.run.result.as_deref(), Some("aaaaaaaa"));
        assert!(took > Duration::from_millis(1400), "{took:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_server_that_cannot_be_reached_is_not_called_busy() -> TestResult {
    let gone = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let fixture = Fixture::new(
        Machine::with(4, 8 * GIB),
        json!([{ "reply": reply("unused") }]),
    )?;
    let client = fixture.start().await?;
    let model = ModelSettings::openai(
        protocol::ModelName::try_from("m".to_owned())?,
        protocol::Endpoint::try_from(format!("http://{gone}/v1"))?,
        None,
    );
    client
        .call(Request::Setup {
            root: fixture.temp.path().join("work"),
            model,
            make_default: true,
        })
        .await?;
    let run = client.submit("main", "hello").await?;
    let mut live = client.runtime.follow(run).await.map_err(|e| e.message)?;
    while let Some(update) = timeout(DEADLINE, live.next()).await? {
        if let protocol::Update::Waiting {
            reason: Some(reason),
        } = update
            && reason.contains("cannot connect")
        {
            assert!(
                reason.starts_with("waiting for the model: cannot connect to"),
                "{reason}"
            );
            client.call(Request::Cancel { run }).await?;
            assert_eq!(client.finished(run).await?.run.status, RunState::Cancelled);
            return Ok(());
        }
    }
    Err("never said it was waiting for the model".into())
}

#[tokio::test]
async fn a_server_that_stays_away_ends_the_task_after_the_wait_limit() -> TestResult {
    for (reply, said) in [
        (busy(0), "at capacity"),
        (
            json!({ "interrupted": "the stream broke off" }),
            "broke off",
        ),
    ] {
        let script = json!([{ "reply": reply }]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client
            .runtime
            .gives_up_on_busy_models_after(Duration::from_millis(300));
        let run = client.start("main", "work", None).await?;
        let report = client.finished(run).await?;
        assert_eq!(report.run.status, RunState::Failed, "{report:?}");
        assert!(report.run.error.is_some_and(|error| error.contains(said)));
        client.runtime.shutdown().await;
    }
    Ok(())
}
