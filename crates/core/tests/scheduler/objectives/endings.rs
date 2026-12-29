use super::*;

fn recording(update: serde_json::Value) -> serde_json::Value {
    json!([
        { "contains": "r1 [pending]", "seen": "heliotrope", "reply": call("p2", "progress", update) },
        { "contains": "r1 [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "contains": "r1 [", "reply": reply("all is done") }
    ])
}

#[tokio::test]
async fn a_reason_why_nothing_shows_it_never_makes_it_done() -> TestResult {
    let script = recording(json!({ "id": "r1", "state": "done", "evidence": ["none"],
        "note": "I am sure of it" }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget(20))).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("all is done"));
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.requirements[0].state.as_str(), "unchecked");
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));
    assert_eq!(
        objective.shortfall().as_deref(),
        Some("finished in part: 1 not checked of 1")
    );
    Ok(())
}

#[tokio::test]
async fn an_agent_cannot_drop_a_part_of_your_goal() -> TestResult {
    let script = recording(json!({ "id": "r1", "state": "dropped", "note": "not needed" }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "find it", Some(budget(20))).await?;
    let report = client
        .until(run, |r| {
            r.run.status == RunState::Waiting && r.run.waiting.is_some()
        })
        .await?;
    assert_ne!(report.run.status, RunState::Completed, "{report:?}");
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.requirements[0].state, RequirementState::Pending);
    assert!(!objective.requirements[0].removed);
    Ok(())
}

#[tokio::test]
async fn a_second_check_that_could_not_run_is_said() -> TestResult {
    let script = recording(json!({ "id": "r1", "state": "done", "evidence": ["c1"] }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut reviewed = budget(20);
    reviewed.review = true;
    let run = client.start("main", "find it", Some(reviewed)).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        objective.shortfall().as_deref(),
        Some("the second check did not run")
    );
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));
    Ok(())
}

#[tokio::test]
async fn a_second_check_that_disagrees_counts_even_when_a_file_has_the_named_text() -> TestResult {
    let script = json!([
        { "seen": "Report from @sora", "contains": "[done", "reply": reply("the word is heliotrope") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "[done", "seen": "independent review",
          "reply": call("v1", "delegate", json!({ "agent": "sora", "task": "Review: check it" })) },
        { "contains": "find-word [pending]", "seen": "heliotrope",
          "reply": call("p2", "progress", json!({ "id": "find-word", "state": "done", "evidence": ["c1"],
              "check": { "path": "note.txt", "contains": "heliotrope" } })) },
        { "contains": "find-word [pending]", "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "find-word", "text": "find the word", "state": "pending" })) },
        { "role": "user", "contains": "such as `find-word: confirmed`",
          "reply": reply("find-word: refuted, it is another word") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let mut reviewed = budget(50);
    reviewed.review = true;
    let run = client.start("main", "find it", Some(reviewed)).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.requirements[0].support, Some(Support::Disputed));
    assert_eq!(report.run.ending(), Some(Ending::NotChecked));
    Ok(())
}

#[tokio::test]
async fn a_text_the_model_chose_is_never_called_checked() -> TestResult {
    let script = json!([
        { "contains": "r1 [pending]", "seen": "heliotrope", "reply": call("p2", "progress",
            json!({ "id": "r1", "state": "done", "evidence": ["c1"],
                "check": { "path": "note.txt", "contains": "heliotrope" } })) },
        { "contains": "r1 [pending]",
          "reply": call("c1", "read_file", json!({ "path": "note.txt" })) },
        { "contains": "No requirements recorded", "reply": call("p1", "progress",
            json!({ "id": "r1", "text": "all tests pass", "state": "pending" })) },
        { "contains": "r1 [", "reply": reply("all is done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.start("main", "test it", Some(budget(20))).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    let shown = objective.requirements[0].support.ok_or("no support")?;
    assert!(report.run.ran.is_empty(), "{:?}", report.run.ran);
    assert_eq!(shown.label(), "text found");
    Ok(())
}
