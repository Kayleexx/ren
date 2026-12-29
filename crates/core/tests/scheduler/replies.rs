use super::*;

fn words(from: &str) -> String {
    (0..200)
        .map(|n| format!("{from}{n}"))
        .collect::<Vec<_>>()
        .join(" ")
}

pub(super) async fn said(client: &Client) -> TestResult<Vec<protocol::MessageView>> {
    match client
        .call(Request::Conversation {
            workspace: client.workspace,
            agent: AgentName::main(),
        })
        .await?
    {
        Response::Conversation(messages) => Ok(messages),
        other => Err(format!("{other:?}").into()),
    }
}

#[tokio::test]
async fn a_stopped_reply_keeps_its_words_and_is_never_taken_for_an_answer() -> TestResult {
    let whole = words("harbour");
    let script = json!([
        { "seen": "harbour3", "reply": reply("LEAKED") },
        { "contains": "and now?", "reply": reply("a new answer") },
        { "contains": "write a lot", "word_ms": 20, "reply": reply(&whole) },
        { "reply": reply("a new answer") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "write a lot").await?;
    client.until(run, |r| r.steps.len() == 1).await?;
    sleep(Duration::from_millis(500)).await;
    client.call(Request::Cancel { run }).await?;

    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Cancelled);
    assert_eq!(report.run.result, None);
    let kept = report.incomplete.ok_or("the words are gone")?;
    assert!(kept.starts_with("harbour0 harbour1 harbour2 harbour3"));
    assert!(whole.starts_with(&kept) && kept.len() < whole.len());

    let shown = said(&client).await?;
    let last = shown.last().ok_or("nothing shown")?;
    assert_eq!((last.incomplete, &last.content), (true, &kept));
    assert!(shown.iter().rev().skip(1).all(|m| !m.incomplete));

    let next = client.submit("main", "and now?").await?;
    let report = client.finished(next).await?;
    assert_eq!(report.run.result.as_deref(), Some("a new answer"));
    assert_eq!(report.incomplete, None);
    let notes = client
        .call(Request::Memories {
            workspace: client.workspace,
            query: None,
            history: true,
            limit: 50,
        })
        .await?;
    assert!(!format!("{notes:?}").contains("harbour"), "{notes:?}");
    Ok(())
}

#[tokio::test]
async fn a_reply_is_saved_while_it_is_written_and_a_restart_starts_it_clean() -> TestResult {
    let whole = words("lantern");
    let script = json!([
        { "contains": "slow one", "word_ms": 20, "times": 1, "reply": reply(&whole) },
        { "reply": reply("whole answer") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "slow one").await?;
    let early = client
        .until(run, |r| r.incomplete.as_ref().is_some_and(|t| t.len() > 20))
        .await?;
    assert!(whole.starts_with(&early.incomplete.unwrap_or_default()));
    client.runtime.shutdown().await;
    drop(client);

    let script = json!([{ "reply": reply("whole answer") }]);
    std::fs::write(fixture.temp.path().join("script.json"), script.to_string())?;
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("whole answer"));
    assert_eq!(report.incomplete, None);
    assert!(said(&client).await?.iter().all(|m| !m.incomplete));
    Ok(())
}

#[tokio::test]
async fn a_key_typed_into_a_stopped_task_is_not_repeated_in_a_new_chat() -> TestResult {
    let key = concat!("ghp_", "0123456789abcdefghijABCDEFGHIJ012345");
    let script = json!([
        { "contains": "hello", "seen": "ghp_0123", "reply": reply("LEAKED") },
        { "contains": "hello", "seen": "Unfinished from earlier", "reply": reply("noted") },
        { "contains": "upload it", "reply": { "terminal_error": "cut off" } },
        { "reply": reply("nothing carried") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .submit("main", &format!("upload it with {key}"))
        .await?;
    client.finished(run).await?;
    client.new_conversation("main").await?;
    let run = client.submit("main", "hello").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("noted"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_server_that_is_busy_for_a_few_seconds_does_not_end_the_task() -> TestResult {
    let script = json!([
        { "times": 4, "reply": { "transient_error": "busy" } },
        { "reply": reply("there you are") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "hello").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("there you are"),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_failed_turn_that_had_asked_a_helper_says_so_later() -> TestResult {
    let script = json!([
        { "contains": "how far", "seen": "had asked @sora (failed)]", "reply": reply("told") },
        { "contains": "how far", "reply": reply("nothing was asked") },
        { "role": "user", "contains": "have it looked at", "times": 1, "reply": { "response": {
            "finish_reason": "tool_calls", "tool_calls": [{ "id": "d1", "name": "delegate",
                "arguments": { "agent": "sora", "task": "look at it" } }] } } },
        { "reply": { "terminal_error": "cut off" } }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client
        .permit("main", "delegate", protocol::Permission::Allow)
        .await?;
    let run = client.submit("main", "have it looked at").await?;
    client.finished(run).await?;
    let run = client.submit("main", "how far has it got?").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("told"), "{report:?}");
    Ok(())
}
