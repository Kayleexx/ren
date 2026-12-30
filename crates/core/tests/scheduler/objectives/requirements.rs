use super::*;

#[tokio::test]
async fn a_requirement_is_neither_finished_nor_assigned_before_what_it_needs() -> TestResult {
    let script = json!([
        { "seen": "recorded r2: unchecked", "reply": reply("finished") },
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
    assert_eq!(
        requirement(&objective, "r2")?.state,
        RequirementState::Unchecked
    );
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
        { "seen": "recorded r", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "reply": call("p1", "progress", json!({ "updates": [
            pending("r1", &[]), pending("r2", &["r1"]), pending("r3", &["r4?"]), pending("r4", &[]),
            done("r1"), done("r2"),
            { "id": "r4", "state": "blocked", "note": "no access" }, done("r3") ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "read_file", protocol::Permission::Ask)
        .await?;
    let run = client.start("main", "four parts", Some(budget(10))).await?;
    let stopped = client
        .until(run, |r| !r.approvals.is_empty())
        .await?
        .objective
        .ok_or("no objective")?;
    for id in ["r1", "r2", "r3"] {
        assert_eq!(
            requirement(&stopped, id)?.state,
            RequirementState::Unchecked,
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
    assert_eq!(
        requirement(&reworded, "r3")?.state,
        RequirementState::Unchecked
    );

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
        { "seen": "another goal", "times": 1,
          "reply": call("p2", "progress", json!({ "updates": [done("r1")] })) },
        { "seen": "another goal", "reply": reply("redone") },
        { "seen": "recorded r", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "reply": call("p1", "progress", json!({ "updates": [
            pending("r1", &[]), pending("r2", &["r1"]), done("r1"), done("r2") ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "read_file", protocol::Permission::Ask)
        .await?;
    let run = client.start("main", "two parts", Some(budget(10))).await?;
    let asked = client.until(run, |r| !r.approvals.is_empty()).await?;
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
        .call(protocol::Request::Decide {
            operation: asked.approvals[0].operation,
            decision: protocol::Decision::AllowOnce,
        })
        .await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        requirement(&objective, "r1")?.state,
        RequirementState::Unchecked
    );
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
    let report = client.finished(run).await?;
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
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    for id in ["r1", "r2"] {
        assert!(requirement(&objective, id).is_err(), "{id}: {objective:?}");
    }
    Ok(())
}

#[tokio::test]
async fn a_reworded_requirement_says_how_to_send_it_again() -> TestResult {
    let script = json!([
        { "seen": "recorded r1: blocked", "reply": reply("understood") },
        { "seen": "send it again without `text`", "reply": call("p3", "progress", json!({
            "updates": [{ "id": "r1", "state": "blocked", "note": "nothing to read" }] })) },
        { "seen": "recorded r1", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "something else", "state": "pending" } ] })) },
        { "reply": call("p1", "progress", json!({ "updates": [
            { "id": "r1", "text": "every module listed", "state": "pending" } ] })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "list the modules", Some(budget(8)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("understood"),
        "{report:?}"
    );
    Ok(())
}
