use super::*;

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
        { "contains": "r1 [unchecked", "delay_ms": 800, "reply": reply("the word is heliotrope") },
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
                    .any(|q| q.state == RequirementState::Unchecked)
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
        assert_eq!((r1.state, r1.revision), (RequirementState::Unchecked, 1));
        assert_eq!(objective.goal_revision, 1);
        assert_eq!(objective.history.len(), 1);
        assert_eq!(r2.removed, remove);
        if remove {
            assert_eq!(r2.state, RequirementState::Dropped);
        } else {
            assert_eq!((r2.state, r2.revision), (RequirementState::Unchecked, 2));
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
        { "contains": "r1 [unchecked", "reply": reply("finished") },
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
        RequirementState::Unchecked,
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
