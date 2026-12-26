use super::*;

fn after_a_no() -> serde_json::Value {
    json!([
        { "role": "tool", "contains": "until the user asks", "reply": reply("left it") },
        { "role": "tool", "contains": "error: the user denied", "reply": create("other.txt", "x\n") },
        { "role": "tool", "contains": "created other.txt", "reply": reply("made it") },
        { "role": "user", "contains": "now make it", "reply": create("other.txt", "x\n") },
        { "role": "user", "reply": create("build.rs", "fn main() {}\n") }
    ])
}

#[tokio::test]
async fn after_a_no_the_task_changes_nothing_more_until_the_user_asks_again() -> TestResult {
    for auto in [false, true] {
        let work = Work::new(after_a_no()).await?;
        if auto {
            work.auto().await?;
        }
        let run = work.client.submit("main", "set up the build").await?;
        let question = work.asked(run).await?;
        work.answer(&question, Decision::Deny).await?;
        let report = work.client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("left it"), "{report:?}");
        assert!(report.edits.is_empty(), "{report:?}");
        assert!(!work.at("other.txt").exists() && !work.at("build.rs").exists());

        work.auto().await?;
        let next = work.client.submit("main", "now make it").await?;
        let report = work.client.finished(next).await?;
        assert_eq!(report.run.result.as_deref(), Some("made it"), "{report:?}");
        assert!(work.at("other.txt").exists());
    }
    Ok(())
}

#[tokio::test]
async fn continuing_a_task_keeps_the_no_and_changing_its_goal_lifts_it() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "created other.txt", "delay_ms": 60_000, "reply": reply("late") },
        { "seen": "also make the other file", "reply": create("other.txt", "x\n") },
        { "role": "tool", "contains": "until the user asks", "delay_ms": 1500, "reply": read("note.txt") },
        { "role": "tool", "contains": "error: the user denied", "reply": create("other.txt", "x\n") },
        { "role": "user", "contains": "continue", "reply": create("other.txt", "x\n") },
        { "role": "user", "reply": create("build.rs", "fn main() {}\n") }
    ]);
    let work = Work::new(script).await?;
    work.auto().await?;
    let refused = |report: &RunReport| {
        let why = |step: &protocol::RunStep| step.why.clone().unwrap_or_default();
        report
            .steps
            .iter()
            .any(|step| why(step).contains("until the user asks"))
    };
    let first = work.client.submit("main", "set up the build").await?;
    work.answer(&work.asked(first).await?, Decision::Deny)
        .await?;
    work.client.until(first, refused).await?;
    work.client.call(Request::Cancel { run: first }).await?;
    let next = match work.client.call(Request::Continue { run: first }).await? {
        Response::Accepted(run) => run,
        other => return Err(format!("{other:?}").into()),
    };
    work.client.until(next, refused).await?;
    work.client.call(Request::Cancel { run: next }).await?;

    let budget = Budget {
        edits: true,
        ..crate::objectives::budget(50)
    };
    let goal = work
        .client
        .start("main", "set up the build", Some(budget))
        .await?;
    work.answer(&work.asked(goal).await?, Decision::Deny)
        .await?;
    work.client.until(goal, refused).await?;
    assert!(!work.at("other.txt").exists());
    let text = "also make the other file".to_owned();
    work.client
        .objective(goal, ObjectiveAction::Add { text })
        .await?;
    work.client
        .until(goal, |report| !report.edits.is_empty())
        .await?;
    assert!(work.at("other.txt").exists());
    work.client.call(Request::Cancel { run: goal }).await?;
    Ok(())
}
