use super::context::{call_model, correct, draft, finish_with, outdated, roles, start, step};
use super::*;
use protocol::{Permission, Urgency};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn ask(db: &mut Database, ws: WorkspaceId, n: u128) -> Outcome<RunId> {
    let (run, _) = db.ask_helper(
        ws,
        &AgentName::main(),
        &name("sora")?,
        &task("what is the limit")?,
        request(n),
    )?;
    Ok(run)
}

fn team(db: &mut Database, ws: WorkspaceId) -> Outcome {
    another(db, ws, "sora", 100).map_err(|e| e.to_string())?;
    Ok(())
}

fn answer_as_helper(db: &mut Database, parent: RunId) -> Outcome {
    let child = db.inspect_run(parent)?.children[0].id;
    let helper = db.claim(child)?.ok_or("helper not claimed")?;
    let (invocation, _) = call_model(db, &helper)?;
    assert_eq!(finish_with(db, &helper, invocation)?, Committed::Accepted);
    Ok(())
}

#[test]
fn a_report_lands_in_the_asking_conversation_without_a_model_call() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    let parent = ask(&mut db, ws, 1)?;
    assert_eq!(ask(&mut db, ws, 1)?, parent);
    assert_eq!(db.run(parent)?.status, RunState::Waiting);
    assert!(db.claim(parent)?.is_none());

    answer_as_helper(&mut db, parent)?;

    let report = db.inspect_run(parent)?;
    assert_eq!(report.run.status, RunState::Completed);
    assert_eq!(report.spent.model_calls, 1);
    assert_eq!(report.children.len(), 1);
    let said = db.conversation(ws, &AgentName::main())?;
    assert_eq!(said.len(), 2);
    let shown = said[1].report.as_ref().ok_or("no report")?;
    assert_eq!(shown.helper.as_str(), "sora");
    assert!(!shown.outdated);
    assert!(said[1].content.starts_with("@sora reported:"));

    let (_, next) = start(&mut db, ws, "and what follows from it?", 2)?;
    let history = db.transcript(&next, usize::MAX)?;
    assert!(
        history
            .iter()
            .any(|e| e.message.content.starts_with("@sora reported:"))
    );
    Ok(())
}

#[test]
fn an_asked_report_carries_graph_reads_into_a_later_model_call() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    for agent in ["main", "sora"] {
        db.set_permission(ws, &name(agent)?, "shared_memory", Permission::Allow)?;
    }
    let fact = db.remember(
        ws,
        &draft(
            "graph: limit=Limit | uses | amber=Amber",
            Urgency::Knowledge,
            None,
        )?,
        request(1),
    )?;
    assert!(db.project_connections()?);
    let report = ask(&mut db, ws, 2)?;
    let child = db.inspect_run(report)?.children[0].id;
    let helper = db.claim(child)?.ok_or("helper not claimed")?;
    let Begin::Ready(invocation, snapshot) = db.begin_invocation(&helper, 32_768, |snapshot| {
        Ok((snapshot, "{}".to_owned(), Vec::new(), Vec::new()))
    })?
    else {
        return Err("helper did not start".into());
    };
    assert_eq!(snapshot.connections.len(), 1);
    assert_eq!(
        db.complete(&helper, invocation, &answer("Amber", vec![]))?,
        Committed::Accepted
    );
    let (_, next) = start(&mut db, ws, "continue that report", 3)?;
    let (invocation, _) = call_model(&mut db, &next)?;
    correct(
        &mut db,
        ws,
        fact.id,
        1,
        "graph: limit=Limit | uses | cobalt=Cobalt",
    )?;
    assert!(outdated(finish_with(&mut db, &next, invocation)?));
    let Begin::Ready(_, snapshot) = db.begin_invocation(&next, 32_768, |snapshot| {
        Ok((snapshot, "{}".to_owned(), Vec::new(), Vec::new()))
    })?
    else {
        return Err("repair did not start".into());
    };
    assert!(snapshot.history.iter().all(|entry| entry.run != report));
    assert!(snapshot.earlier.iter().all(|entry| entry.run != report));
    Ok(())
}

#[test]
fn a_report_stops_holding_when_what_the_helper_read_changes() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    let theirs = draft("the limit is 10", Urgency::Knowledge, Some("sora"))?;
    let fact = db.remember(ws, &theirs, request(1))?.id;
    let parent = ask(&mut db, ws, 2)?;
    answer_as_helper(&mut db, parent)?;

    let (_, next) = start(&mut db, ws, "use that report", 3)?;
    let (invocation, _) = call_model(&mut db, &next)?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &next, invocation)?));
    assert_eq!(roles(&db, &next)?.last(), Some(&Role::User));

    let said = db.conversation(ws, &AgentName::main())?;
    assert!(
        said.iter()
            .any(|m| m.report.as_ref().is_some_and(|r| r.outdated))
    );
    let history = db.transcript(&next, usize::MAX)?;
    assert!(
        history
            .iter()
            .any(|e| e.message.content.starts_with("[outdated:"))
    );
    let (invocation, _) = call_model(&mut db, &next)?;
    assert_eq!(
        finish_with(&mut db, &next, invocation)?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn a_denial_wins_over_asking_and_cancelling_stops_the_helper() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    db.set_permission(ws, &AgentName::main(), "delegate", Permission::Deny)?;
    assert!(ask(&mut db, ws, 1).is_err());
    assert_eq!(count(&db, "SELECT count(*) FROM runs")?, 0);

    db.set_permission(ws, &AgentName::main(), "delegate", Permission::Ask)?;
    let parent = ask(&mut db, ws, 2)?;
    assert!(!db.needs_user(parent)?);
    let child = db.inspect_run(parent)?.children[0].id;
    db.cancel(parent)?;
    assert_eq!(db.run(child)?.status, RunState::Cancelled);
    let said = db.conversation(ws, &AgentName::main())?;
    assert!(said.iter().all(|m| m.report.is_none()));
    Ok(())
}

#[test]
fn a_failed_helper_fails_the_request_with_its_reason() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    let parent = ask(&mut db, ws, 1)?;
    let child = db.inspect_run(parent)?.children[0].id;
    let helper = db.claim(child)?.ok_or("helper not claimed")?;
    db.fail(&helper, "the model is gone")?;
    let run = db.run(parent)?;
    assert_eq!(run.status, RunState::Failed);
    assert!(run.error.is_some_and(|e| e.contains("the model is gone")));
    Ok(())
}

#[test]
fn an_asked_task_is_remembered_and_queued_for_learning() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    db.set_learning(ws, Some(protocol::LearningMode::On), None)?;
    let (parent, _) = db.ask_helper(
        ws,
        &AgentName::main(),
        &name("sora")?,
        &task("note that we deploy only on Tuesdays")?,
        request(1),
    )?;
    answer_as_helper(&mut db, parent)?;

    let experiences = "SELECT count(*) FROM memories m JOIN evidence e ON e.memory_id = m.id
                       JOIN agents a ON a.id = m.agent_id
                       WHERE m.kind = 'experience' AND a.name = 'main'";
    assert_eq!(count(&db, experiences)?, 1);
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    assert!(job.transcript.contains("deploy only on Tuesdays"));
    Ok(())
}

#[test]
fn two_agents_asking_each_other_both_finish_in_their_own_conversation() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    let from_main = ask(&mut db, ws, 1)?;
    let (from_sora, _) = db.ask_helper(
        ws,
        &name("sora")?,
        &AgentName::main(),
        &task("check my numbers")?,
        request(2),
    )?;
    answer_as_helper(&mut db, from_sora)?;
    answer_as_helper(&mut db, from_main)?;

    for (agent, parent, helper) in [("main", from_main, "sora"), ("sora", from_sora, "main")] {
        let said = db.conversation(ws, &name(agent)?)?;
        assert_eq!(said.len(), 2, "{agent}");
        assert!(said.iter().all(|m| m.run == parent), "{agent}");
        let report = said[1].report.as_ref().ok_or("no report")?;
        assert_eq!(report.helper.as_str(), helper);
    }
    Ok(())
}

#[test]
fn a_report_survives_a_restart_and_lands_in_the_conversation_that_asked() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    team(&mut db, ws)?;
    let parent = ask(&mut db, ws, 1)?;
    let child = db.inspect_run(parent)?.children[0].id;
    db.claim(child)?.ok_or("helper not claimed")?;
    db.recover()?;
    assert_eq!(db.run(parent)?.status, RunState::Waiting);

    db.new_session(ws, &AgentName::main())?;
    answer_as_helper(&mut db, parent)?;

    assert!(db.conversation(ws, &AgentName::main())?.is_empty());
    let asked_in = db
        .sessions(ws, None, false)?
        .into_iter()
        .find(|s| s.agent.is_main() && !s.current && s.tasks == 1)
        .ok_or("the asking conversation is gone")?;
    db.change_session(ws, asked_in.id, &protocol::SessionChange::Open)?;
    let said = db.conversation(ws, &AgentName::main())?;
    assert!(said.iter().any(|m| m.report.is_some()));
    Ok(())
}

#[test]
fn a_goal_finished_when_a_thousand_are_kept_says_it_is_not_checked() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let budget = protocol::Budget {
        tokens: 100_000,
        calls: None,
        active_secs: 600,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
        edits: false,
    };
    let mut goals = Vec::new();
    for id in [900_001, 900_002] {
        if id == 900_002 {
            for n in 0..u128::from(MAX_KEPT) - 1 {
                let (run, _) =
                    db.submit(workspace, &AgentName::main(), &task("old")?, request(n + 1))?;
                db.cancel(run)?;
                db.connection.execute(
                    "INSERT INTO kept (run_id, kept_at) VALUES (?1, 0)",
                    [run.to_string()],
                )?;
            }
        }
        let main = AgentName::main();
        let goal = task("find the port")?;
        let (run, _) = db.submit_with(workspace, &main, &goal, request(id), Some(&budget), None)?;
        let execution = db.claim(run)?.ok_or("not claimed")?;
        let (invocation, _) = call_model(&mut db, &execution)?;
        finish_with(&mut db, &execution, invocation)?;
        assert_eq!(db.run(run)?.status, RunState::Completed);
        goals.push(run);
    }
    let mut said = |run| -> Outcome<Option<String>> {
        let goal = db.objective(run)?.ok_or("no goal")?;
        Ok(goal.stop_detail)
    };
    assert_eq!(said(goals[0])?, None);
    assert!(said(goals[1])?.is_some_and(|said| said.contains("not checked")));
    db.set_kept(goals[0], true)?;
    Ok(())
}

#[test]
fn an_automatic_redo_gets_twice_what_the_goal_used_and_is_marked_at_once() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let budget = protocol::Budget {
        tokens: 100_000,
        calls: None,
        active_secs: 600,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
        edits: false,
    };
    let main = AgentName::main();
    let goal = task("find the port")?;
    let (run, _) = db.submit_with(workspace, &main, &goal, request(1), Some(&budget), None)?;
    let execution = db.claim(run)?.ok_or("not claimed")?;
    for n in 0..6 {
        let (invocation, _) = call_model(&mut db, &execution)?;
        step(&mut db, &execution, invocation, &format!("s{n}"))?;
    }
    let (invocation, _) = call_model(&mut db, &execution)?;
    finish_with(&mut db, &execution, invocation)?;
    let spent = db.objective(run)?.ok_or("no goal")?.spent;
    assert_eq!(spent.calls, 7);
    let verdict = serde_json::json!({ "run": run, "agent": "main", "input": "find the port",
        "holding": "broken", "items": [], "checked_at": 1 });
    db.connection.execute(
        "UPDATE kept SET auto = 1, verdict_json = ?1",
        [verdict.to_string()],
    )?;
    assert!(matches!(db.redo(run, request(2))?, Redo::Started(_)));
    let next: String = db
        .connection
        .query_row("SELECT run_id FROM auto_redos", [], |row| row.get(0))?;
    let redo = db.objective(next.parse()?)?.ok_or("no redo")?;
    assert_eq!(redo.budget.calls, Some(14));
    Ok(())
}
