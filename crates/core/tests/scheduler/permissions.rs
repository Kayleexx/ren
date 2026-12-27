use super::*;

#[tokio::test]
async fn allowing_a_tool_never_answers_a_question_about_a_folder() -> TestResult {
    let outside = tempfile::Builder::new().prefix("theirs").tempdir()?;
    let secret = outside.path().join("theirs.txt");
    std::fs::write(&secret, "kept-to-myself")?;
    let script = json!([
        { "role": "tool", "contains": "kept-to-myself", "reply": reply("read it") },
        { "role": "user", "reply": calls("read_file", json!({ "path": secret })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "look around").await?;
    client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;

    client
        .permit("main", "read_file", Permission::Allow)
        .await?;
    tokio::time::sleep(Duration::from_millis(400)).await;

    let report = client.inspect(run).await?;
    assert_eq!(report.run.status, RunState::Waiting, "{report:?}");
    assert_eq!(client.activity().await?.approvals.len(), 1, "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_denied_action_never_happens_and_a_late_cancel_changes_nothing() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "split",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "the user denied", "reply": reply("did it myself") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let run = client.submit("main", "split this").await?;
    client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let question = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    client
        .call(Request::Decide {
            operation: question.operation,
            decision: Decision::Deny,
        })
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("did it myself"));
    assert!(report.children.is_empty());
    // Completion was committed first, so it stands.
    client.call(Request::Cancel { run }).await?;
    assert_eq!(client.inspect(run).await?.run.status, RunState::Completed);
    client.all_rest().await
}
