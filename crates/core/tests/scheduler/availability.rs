use super::{objectives::budget, *};

#[tokio::test]
async fn an_agent_with_blocked_work_answers_something_new_and_the_old_work_stays_apart()
-> TestResult {
    let script = json!([
        { "contains": "hello there", "role": "user", "seen": "split this", "reply": reply("leaked") },
        { "contains": "hello there", "role": "user", "seen": "read every page", "reply": reply("leaked") },
        { "contains": "hello there", "role": "user", "reply": reply("hello") },
        { "role": "user", "contains": "split this",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "the user denied", "reply": reply("did it myself") },
        { "seen": "page 1.", "reply": reply("all pages read") },
        { "seen": "page 0.", "reply": calls("read_file", json!({ "path": "f1.txt" })) },
        { "reply": calls("read_file", json!({ "path": "f0.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    for k in 0..2 {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let asking = client.submit("main", "split this").await?;
    client
        .until(asking, |r| r.run.status == RunState::Waiting)
        .await?;
    let goal = client
        .start("main", "read every page", Some(budget(1)))
        .await?;
    client
        .until(goal, |r| r.run.status == RunState::Waiting)
        .await?;

    let new = client.submit("main", "hello there").await?;
    let answered = client.finished(new).await?;
    assert_eq!(answered.run.result.as_deref(), Some("hello"));
    for held in [asking, goal] {
        assert_eq!(client.inspect(held).await?.run.status, RunState::Waiting);
    }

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
    let again = client
        .call(Request::Decide {
            operation: question.operation,
            decision: Decision::AllowOnce,
        })
        .await;
    let refused = format!("{again:?}");
    assert!(refused.contains("already answered"), "{refused}");
    assert_eq!(
        client.finished(asking).await?.run.result.as_deref(),
        Some("did it myself")
    );
    client
        .objective(goal, ObjectiveAction::Raise { budget: budget(20) })
        .await?;
    client.objective(goal, ObjectiveAction::Resume).await?;
    assert_eq!(
        client.finished(goal).await?.run.result.as_deref(),
        Some("all pages read")
    );
    client.all_rest().await
}

#[tokio::test]
async fn a_working_or_unreachable_goal_lets_a_new_message_through() -> TestResult {
    for unreachable in [false, true] {
        let script = json!([
            { "contains": "hello there", "role": "user", "reply": reply("hello") },
            if unreachable {
                json!({ "reply": { "transient_error": "busy" } })
            } else {
                json!({ "delay_ms": 100,
                    "reply": calls("calculator", json!({ "expression": "1 + 1" })) })
            }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        let goal = client
            .start("main", "keep going", Some(budget(200)))
            .await?;
        client
            .until(goal, |r| r.run.status == RunState::Running)
            .await?;
        let new = client.submit("main", "hello there").await?;
        let answered = client.finished(new).await?;
        assert_eq!(
            answered.run.result.as_deref(),
            Some("hello"),
            "unreachable {unreachable}"
        );
        assert!(
            !matches!(
                client.inspect(goal).await?.run.status,
                RunState::Completed | RunState::Failed
            ),
            "unreachable {unreachable}"
        );
        client.call(Request::Cancel { run: goal }).await?;
        client.all_rest().await?;
    }
    Ok(())
}

#[tokio::test]
async fn approved_work_is_not_left_behind_a_running_goal() -> TestResult {
    for (decision, result) in [
        (Decision::Deny, "did it myself"),
        (Decision::AllowOnce, "used the help"),
    ] {
        let script = json!([
            { "role": "user", "contains": "split this",
              "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
            { "role": "tool", "contains": "the user denied", "reply": reply("did it myself") },
            { "role": "tool", "contains": "found it", "reply": reply("used the help") },
            { "role": "user", "contains": "the part", "reply": reply("found it") },
            { "delay_ms": 100, "reply": calls("calculator", json!({ "expression": "1 + 1" })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client.agent("sora").await?;
        let asking = client.submit("main", "split this").await?;
        client
            .until(asking, |r| r.run.status == RunState::Waiting)
            .await?;
        let goal = running_goal(&client, "main").await?;
        let question = client
            .activity()
            .await?
            .approvals
            .pop()
            .ok_or("not asked")?;
        client
            .call(Request::Decide {
                operation: question.operation,
                decision,
            })
            .await?;
        assert_eq!(
            client.finished(asking).await?.run.result.as_deref(),
            Some(result)
        );
        still_running(&client, goal).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_helper_busy_with_its_own_goal_still_answers_ask() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "the part", "reply": reply("found it") },
        { "delay_ms": 100, "reply": calls("calculator", json!({ "expression": "1 + 1" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let goal = running_goal(&client, "sora").await?;
    let Response::Accepted(asked) = client
        .call(Request::Delegate {
            workspace: client.workspace,
            agent: AgentName::main(),
            helper: AgentName::try_from("sora".to_owned())?,
            text: TaskText::try_from("the part".to_owned())?,
        })
        .await?
    else {
        return Err("not accepted".into());
    };
    client.finished(asked).await?;
    still_running(&client, goal).await
}

async fn running_goal(client: &Client, agent: &str) -> TestResult<RunId> {
    let goal = client.start(agent, "keep going", Some(budget(200))).await?;
    client
        .until(goal, |r| r.run.status == RunState::Running)
        .await?;
    Ok(goal)
}

async fn still_running(client: &Client, goal: RunId) -> TestResult {
    let report = client.inspect(goal).await?;
    assert!(
        !matches!(
            report.run.status,
            RunState::Completed | RunState::Failed | RunState::Cancelled
        ),
        "{report:?}"
    );
    assert!(report.objective.is_some_and(|o| o.stop.is_none()));
    client.call(Request::Cancel { run: goal }).await?;
    client.all_rest().await
}

#[tokio::test]
async fn a_helper_busy_with_its_own_goal_makes_room_for_work_your_task_hands_it() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "the part", "reply": reply("found it") },
        { "role": "user", "contains": "please help",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "found it", "reply": reply("done") },
        { "delay_ms": 100, "reply": calls("calculator", json!({ "expression": "1 + 1" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let goal = running_goal(&client, "sora").await?;
    let asked = client.submit("main", "please help").await?;
    client.finished(asked).await?;
    still_running(&client, goal).await
}

#[tokio::test]
async fn a_hurried_message_is_answered_between_the_steps_of_a_working_task() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "side question", "reply": reply("quick answer") },
        { "role": "user", "contains": "later message", "seen": "long done", "reply": reply("in turn") },
        { "role": "user", "contains": "later message", "reply": reply("out of turn") },
        { "role": "user", "contains": "long job", "delay_ms": 700,
          "reply": calls("calculator", json!({ "expression": "1 + 1" })) },
        { "role": "tool", "seen": "side question", "reply": reply("mixed up") },
        { "role": "tool", "delay_ms": 200, "reply": reply("long done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let long = client.submit("main", "long job").await?;
    client
        .until(long, |r| r.run.status == RunState::Running)
        .await?;
    let later = client.submit("main", "later message").await?;
    let Response::Accepted(side) = client
        .call(Request::Submit {
            workspace: client.workspace,
            agent: AgentName::main(),
            text: TaskText::try_from("side question".to_owned())?,
            objective: None,
            now: true,
        })
        .await?
    else {
        return Err("not accepted".into());
    };
    let answered = client.finished(side).await?;
    assert_eq!(answered.run.result.as_deref(), Some("quick answer"));
    let unfinished = client.inspect(long).await?.run.status;
    assert!(unfinished != RunState::Completed, "{unfinished:?}");
    assert_eq!(client.inspect(later).await?.run.status, RunState::Queued);
    let report = client.finished(long).await?;
    assert_eq!(report.run.result.as_deref(), Some("long done"));
    let last = client.finished(later).await?;
    assert_eq!(last.run.result.as_deref(), Some("in turn"));
    Ok(())
}

async fn hurried(client: &Client, text: &str) -> TestResult<RunId> {
    match client
        .call(Request::Submit {
            workspace: client.workspace,
            agent: AgentName::main(),
            text: TaskText::try_from(text.to_owned())?,
            objective: None,
            now: true,
        })
        .await?
    {
        Response::Accepted(run) => Ok(run),
        other => Err(format!("{other:?}").into()),
    }
}

#[tokio::test]
async fn a_hurried_task_that_delegates_hears_back_and_goes_on() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "the part", "reply": reply("found it") },
        { "role": "user", "contains": "please help",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "found it", "reply": reply("finished with the report") },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = hurried(&client, "please help").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("finished with the report")
    );
    Ok(())
}

#[tokio::test]
async fn a_hurried_task_approved_while_other_work_runs_goes_first() -> TestResult {
    let step = |seen: &str, next: &str| {
        json!({ "role": "tool", "contains": seen, "delay_ms": 600,
                "reply": calls("calculate", json!({ "expression": next })) })
    };
    let script = json!([
        { "role": "user", "contains": "the part", "reply": reply("found it") },
        { "role": "user", "contains": "please help",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "found it", "reply": reply("urgent done") },
        { "role": "user", "contains": "long job", "delay_ms": 600,
          "reply": calls("calculate", json!({ "expression": "100+11" })) },
        step("111", "200+22"),
        step("222", "300+33"),
        step("333", "400+44"),
        { "role": "tool", "contains": "444", "delay_ms": 600, "reply": reply("long done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let long = client.submit("main", "long job").await?;
    client
        .until(long, |r| r.run.status == RunState::Running)
        .await?;
    let urgent = hurried(&client, "please help").await?;
    client
        .until(urgent, |r| r.run.status == RunState::Waiting)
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
            decision: Decision::AllowOnce,
        })
        .await?;
    let answered = client.finished(urgent).await?;
    assert_eq!(answered.run.result.as_deref(), Some("urgent done"));
    let other = client.inspect(long).await?.run.status;
    assert!(other != RunState::Completed, "{other:?}");
    assert_eq!(
        client.finished(long).await?.run.result.as_deref(),
        Some("long done")
    );
    Ok(())
}

#[tokio::test]
async fn a_queued_message_can_be_moved_ahead_and_is_told_about_the_paused_work() -> TestResult {
    let script = json!([
        { "seen": "paused while you answer: long job", "reply": reply("knows") },
        { "role": "user", "contains": "long job", "delay_ms": 700,
          "reply": calls("calculate", json!({ "expression": "1+1" })) },
        { "role": "tool", "delay_ms": 400, "reply": reply("long done") },
        { "reply": reply("knows nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let long = client.submit("main", "long job").await?;
    client
        .until(long, |r| r.run.status == RunState::Running)
        .await?;
    let asked = client.submit("main", "how far are you?").await?;
    client.call(Request::Hurry { run: asked }).await?;
    let answered = client.finished(asked).await?;
    assert_eq!(answered.run.result.as_deref(), Some("knows"));
    let given = client
        .call(Request::Context {
            run: asked,
            call: None,
        })
        .await?;
    let Response::Context(given) = given else {
        return Err("no context".into());
    };
    assert!(
        given
            .blocks
            .iter()
            .any(|b| b.text == "work that is paused or unfinished")
    );
    let other = client.inspect(long).await?.run.status;
    assert!(other != RunState::Completed, "{other:?}");
    client.finished(long).await?;
    Ok(())
}

#[tokio::test]
async fn a_side_question_is_told_that_paused_changes_are_not_in_the_files_yet() -> TestResult {
    let script = json!([
        { "seen": "not in the user's files yet", "reply": reply("knows") },
        { "role": "user", "contains": "long job",
          "reply": calls("read_file", json!({ "path": "a.txt" })) },
        { "role": "tool", "contains": "changed ", "delay_ms": 900,
          "reply": calls("calculate", json!({ "expression": "1+1" })) },
        { "role": "tool", "contains": "one", "reply": calls("edit_file",
          json!({ "path": "a.txt", "old": "one", "new": "ONE" })) },
        { "role": "tool", "delay_ms": 300, "reply": reply("long done") },
        { "reply": reply("knows nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(fixture.temp.path().join("work/a.txt"), "one\n")?;
    let client = fixture.start().await?;
    let long = client.submit("main", "long job").await?;
    client.until(long, |r| !r.edits.is_empty()).await?;
    let asked = client.submit("main", "how far are you?").await?;
    client.call(Request::Hurry { run: asked }).await?;
    let answered = client.finished(asked).await?;
    assert_eq!(answered.run.result.as_deref(), Some("knows"));
    client.finished(long).await?;
    Ok(())
}

#[tokio::test]
async fn an_agent_that_does_not_exist_is_turned_down_without_asking_the_user() -> TestResult {
    let script = json!([
        { "role": "tool", "contains": "there is no agent you can ask named `shell`",
          "reply": reply("did it myself") },
        { "role": "tool", "contains": "sora", "reply": reply("asked anyway") },
        { "role": "user", "reply": calls("delegate", json!({ "agent": "shell", "task": "ls" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let run = client.submit("main", "list the files").await?;
    let report = client
        .until(run, |r| {
            r.run.status == RunState::Completed || !r.approvals.is_empty()
        })
        .await?;
    assert!(report.approvals.is_empty(), "{report:?}");
    assert_eq!(report.run.result.as_deref(), Some("did it myself"));
    Ok(())
}
