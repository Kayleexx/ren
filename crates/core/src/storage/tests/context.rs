use super::*;
use protocol::{
    MemoryDraft, MemoryEdit, MemoryId, MemoryKind, MemoryStatus, Urgency, state::RunState,
};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;
type Db = Database;

pub(super) fn draft(content: &str, urgency: Urgency, owner: Option<&str>) -> Outcome<MemoryDraft> {
    Ok(MemoryDraft {
        content: content.to_owned(),
        kind: MemoryKind::Fact,
        urgency,
        owner: owner.map(name).transpose()?,
        topics: Vec::new(),
    })
}

pub(super) fn note(
    db: &mut Db,
    ws: WorkspaceId,
    content: &str,
    urgency: Urgency,
    id: u128,
) -> Outcome<MemoryId> {
    let owner = (urgency != Urgency::Rule).then_some("main");
    Ok(db
        .remember(ws, &draft(content, urgency, owner)?, request(id))?
        .id)
}

pub(super) fn correct(
    db: &mut Db,
    ws: WorkspaceId,
    memory: MemoryId,
    revision: u32,
    text: &str,
) -> Outcome {
    let edit = MemoryEdit {
        content: Some(text.to_owned()),
        ..MemoryEdit::default()
    };
    db.revise(ws, memory, revision, &edit)?;
    Ok(())
}

pub(super) fn start(
    db: &mut Db,
    ws: WorkspaceId,
    text: &str,
    id: u128,
) -> Outcome<(RunId, Execution)> {
    let (run, _) = db.submit(ws, &AgentName::main(), &task(text)?, request(id))?;
    Ok((run, db.claim(run)?.ok_or("not claimed")?))
}

pub(super) fn call_model(
    db: &mut Db,
    execution: &Execution,
) -> Outcome<(InvocationId, Vec<String>)> {
    let begun = db.begin_invocation(execution, usize::MAX, |snapshot| {
        let recall = &snapshot.recall;
        let shown: Vec<String> = recall
            .rules
            .iter()
            .chain(&recall.notes)
            .chain(snapshot.changes.iter().map(|(_, note)| note))
            .map(|note| note.text.clone())
            .collect();
        let blocks = recall
            .notes
            .iter()
            .map(|n| (n, None))
            .chain(snapshot.changes.iter().map(|(after, n)| (n, Some(*after))))
            .map(|(n, after_seq)| Block {
                kind: if after_seq.is_some() {
                    "change"
                } else {
                    "note"
                },
                source: n.id.clone(),
                revision: n.revision,
                tokens: 1,
                why: "",
                after_seq,
            })
            .collect();
        Ok((shown, "{}".to_owned(), blocks, Vec::new()))
    })?;
    match begun {
        Begin::Ready(id, shown) => Ok((id, shown)),
        Begin::Ended | Begin::Repaired | Begin::Stopped(_) => Err("the run ended".into()),
    }
}

pub(super) fn finish_with(
    db: &mut Db,
    execution: &Execution,
    invocation: InvocationId,
) -> Outcome<Committed> {
    Ok(db.complete(execution, invocation, &answer("done", Vec::new()))?)
}

pub(super) fn step(
    db: &mut Db,
    execution: &Execution,
    invocation: InvocationId,
    id: &str,
) -> Outcome {
    let call = ToolCall {
        id: id.to_owned(),
        ..call("calculate", serde_json::json!({ "n": id }))
    };
    db.record_tool_turn(execution, invocation, &answer("", vec![call.clone()]))?;
    let operation = db.begin_tool(execution, invocation, &call, Effect::Pure)?;
    db.finish_tool(execution, operation.id, id, true, "4")?;
    Ok(())
}

pub(super) fn roles(db: &Db, execution: &Execution) -> Outcome<Vec<Role>> {
    let history = db.transcript(execution, usize::MAX)?;
    Ok(history.iter().map(|e| e.message.role).collect())
}

pub(super) fn outdated(committed: Committed) -> bool {
    matches!(committed, Committed::Outdated(_))
}

#[test]
fn a_correction_during_the_call_rejects_the_answer() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = note(
        &mut db,
        ws,
        "The database is PostgreSQL",
        Urgency::Knowledge,
        1,
    )?;
    let (_, execution) = start(&mut db, ws, "which database do we use", 2)?;
    let (first, shown) = call_model(&mut db, &execution)?;
    assert!(shown.iter().any(|n| n.contains("PostgreSQL")));
    correct(&mut db, ws, fact, 1, "The database is SQLite")?;

    assert!(outdated(finish_with(&mut db, &execution, first)?));
    assert_eq!(roles(&db, &execution)?, [Role::User]);
    let (second, shown) = call_model(&mut db, &execution)?;
    assert!(shown.iter().any(|n| n.contains("SQLite")), "{shown:?}");
    assert!(!shown.iter().any(|n| n.contains("PostgreSQL")), "{shown:?}");
    assert_eq!(
        finish_with(&mut db, &execution, second)?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn knowledge_that_did_not_exist_when_a_search_found_nothing_counts() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "which database do we use", 1)?;
    let (first, shown) = call_model(&mut db, &execution)?;
    assert!(shown.is_empty());
    note(
        &mut db,
        ws,
        "The database moved to SQLite",
        Urgency::Knowledge,
        2,
    )?;
    assert!(outdated(finish_with(&mut db, &execution, first)?));
    Ok(())
}

#[test]
fn a_note_about_something_else_leaves_an_empty_search_alone() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "which database do we use", 1)?;
    let (first, shown) = call_model(&mut db, &execution)?;
    assert!(shown.is_empty());
    note(&mut db, ws, "Lunch is at noon", Urgency::Knowledge, 2)?;
    assert_eq!(
        finish_with(&mut db, &execution, first)?,
        Committed::Accepted
    );
    assert!(db.repairs(execution.run)?.is_empty());
    Ok(())
}

#[test]
fn what_a_run_could_not_have_read_does_not_unsettle_it() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    another(&mut db, ws, "sora", 100).map_err(|e| e.to_string())?;
    let (_, execution) = start(&mut db, ws, "keep going", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let theirs = draft("sora likes tabs", Urgency::Knowledge, Some("sora"))?;
    db.remember(ws, &theirs, request(2))?;
    db.remember(ws, &draft("shared", Urgency::Knowledge, None)?, request(3))?;
    let remember = call("remember", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![remember.clone()]))?;
    let operation = db.begin_tool(&execution, first, &remember, Effect::Internal)?;
    db.remember_tool(
        &execution,
        operation.id,
        &remember.id,
        MemoryKind::Fact,
        "Noted by this very task",
        &[],
    )?;
    let (second, _) = call_model(&mut db, &execution)?;
    assert_eq!(roles(&db, &execution)?.len(), 3, "kept its own steps");
    assert_eq!(
        finish_with(&mut db, &execution, second)?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn a_topic_search_is_unsettled_by_a_note_nobody_classified() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "go", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, first, &search, Effect::ReadOnly)?;
    db.recall_tool(
        &execution,
        operation.id,
        &search.id,
        "storage",
        Some("database"),
    )?;
    let (second, _) = call_model(&mut db, &execution)?;
    note(&mut db, ws, "no topic given", Urgency::Knowledge, 2)?;
    assert!(outdated(finish_with(&mut db, &execution, second)?));
    Ok(())
}

#[test]
fn an_empty_graph_recall_tool_dependency_repairs_at_the_tool_boundary() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "prepare the release", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, first, &search, Effect::ReadOnly)?;
    db.recall_tool(&execution, operation.id, &search.id, "gateway", None)?;
    let (second, _) = call_model(&mut db, &execution)?;
    note(
        &mut db,
        ws,
        "graph: gateway=Gateway | verifies_with | vault=Vault",
        Urgency::Knowledge,
        2,
    )?;
    assert!(outdated(finish_with(&mut db, &execution, second)?));
    let repairs = db.repairs(execution.run)?;
    assert!(!repairs[0].from_start, "{repairs:?}");
    Ok(())
}

#[test]
fn a_new_decision_is_appended_and_a_changed_note_starts_the_run_over() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = note(
        &mut db,
        ws,
        "The release branch is stable",
        Urgency::Knowledge,
        1,
    )?;
    let (_, execution) = start(&mut db, ws, "prepare the release branch", 2)?;
    let (first, before) = call_model(&mut db, &execution)?;
    step(&mut db, &execution, first, "a")?;

    note(&mut db, ws, "Ship on Fridays", Urgency::Decision, 3)?;
    let (second, shown) = call_model(&mut db, &execution)?;
    assert_eq!(
        shown[..before.len()],
        before[..],
        "what was sent stays as it was"
    );
    assert!(shown.last().is_some_and(|n| n.contains("Fridays")));
    assert_eq!(roles(&db, &execution)?.len(), 3);
    step(&mut db, &execution, second, "b")?;

    correct(&mut db, ws, fact, 1, "The release branch is main")?;
    let (third, shown) = call_model(&mut db, &execution)?;
    assert_eq!(roles(&db, &execution)?, [Role::User]);
    assert!(
        shown.iter().any(|n| n.contains("branch is main")),
        "{shown:?}"
    );
    assert_eq!(
        finish_with(&mut db, &execution, third)?,
        Committed::Accepted
    );
    Ok(())
}

#[test]
fn a_rule_added_during_the_last_call_is_not_missed() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "write it", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    note(&mut db, ws, "Always answer in French", Urgency::Rule, 2)?;
    assert!(outdated(finish_with(&mut db, &execution, first)?));
    let (_, shown) = call_model(&mut db, &execution)?;
    assert!(shown.iter().any(|n| n.contains("French")));
    Ok(())
}

#[test]
fn too_many_late_decisions_rebuild_the_context_with_all_of_them() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "plan", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    step(&mut db, &execution, first, "a")?;
    for n in 0..9 {
        note(
            &mut db,
            ws,
            &format!("decision {n}"),
            Urgency::Decision,
            10 + n,
        )?;
    }
    call_model(&mut db, &execution)?;
    assert_eq!(roles(&db, &execution)?, [Role::User]);
    Ok(())
}

#[test]
fn information_that_keeps_changing_ends_the_run_instead_of_looping() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = note(&mut db, ws, "value 0", Urgency::Knowledge, 1)?;
    let (run, execution) = start(&mut db, ws, "report the value", 2)?;
    for round in 1..=MAX_REDOS + 1 {
        let (invocation, _) = call_model(&mut db, &execution)?;
        correct(&mut db, ws, fact, round, &format!("value {round}"))?;
        assert!(outdated(finish_with(&mut db, &execution, invocation)?));
    }
    let report = db.inspect_run(run)?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(
        report
            .run
            .error
            .is_some_and(|e| e.contains("kept changing"))
    );
    Ok(())
}

#[test]
fn a_change_made_while_the_daemon_was_down_is_found() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = note(&mut db, ws, "port is 80", Urgency::Knowledge, 1)?;
    let (run, execution) = start(&mut db, ws, "which port", 2)?;
    let (first, _) = call_model(&mut db, &execution)?;
    step(&mut db, &execution, first, "a")?;
    db.recover()?;
    correct(&mut db, ws, fact, 1, "port is 443")?;
    let resumed = db.claim(run)?.ok_or("not recovered")?;
    let (_, shown) = call_model(&mut db, &resumed)?;
    assert_eq!(roles(&db, &resumed)?, [Role::User]);
    assert!(shown.iter().any(|n| n.contains("443")));
    Ok(())
}

#[test]
fn an_outdated_run_does_not_act_and_never_repeats_an_outside_action() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "save it", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let remember = call("remember", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![remember.clone()]))?;
    let operation = db.begin_tool(&execution, first, &remember, Effect::Internal)?;
    note(
        &mut db,
        ws,
        "Always save to the archive",
        Urgency::Knowledge,
        2,
    )?;
    assert!(matches!(
        db.authorize(&execution, operation.id, "remember")?,
        Authorization::Outdated(_)
    ));

    let (second, _) = call_model(&mut db, &execution)?;
    let send = call("send", serde_json::json!({}));
    db.record_tool_turn(&execution, second, &answer("", vec![send.clone()]))?;
    let sent = db.begin_tool(&execution, second, &send, Effect::External)?;
    db.finish_tool(&execution, sent.id, &send.id, true, "sent")?;
    note(&mut db, ws, "Never save twice", Urgency::Knowledge, 3)?;
    let begun = db.begin_invocation(&execution, usize::MAX, |_| {
        Ok(((), "{}".to_owned(), Vec::new(), Vec::new()))
    })?;
    assert!(matches!(begun, Begin::Ended));
    let report = db.inspect_run(execution.run)?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(
        report
            .run
            .error
            .is_some_and(|e| e.contains("must not be repeated"))
    );
    Ok(())
}

#[test]
fn a_helpers_answer_stops_holding_when_what_it_read_changes() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    another(&mut db, ws, "sora", 100).map_err(|e| e.to_string())?;
    let theirs = draft("the limit is 10", Urgency::Knowledge, Some("sora"))?;
    let fact = db.remember(ws, &theirs, request(1))?.id;
    let (parent, _) = db.submit(ws, &AgentName::main(), &task("ask sora")?, request(2))?;
    let ask = call("delegate", serde_json::json!({}));
    let (execution, operations) =
        turn(&mut db, parent, &[(&ask, Effect::Internal)]).map_err(|e| e.to_string())?;
    db.delegate(
        &execution,
        operations[0],
        &to_helper("sora", "what is the limit"),
    )??;
    db.suspend(&execution)?;
    let child = db.inspect_run(parent)?.children[0].id;
    let helper = db.claim(child)?.ok_or("no child")?;
    let (invocation, _) = call_model(&mut db, &helper)?;
    assert_eq!(
        finish_with(&mut db, &helper, invocation)?,
        Committed::Accepted
    );

    let resumed = db.claim(parent)?.ok_or("not resumed")?;
    let (invocation, _) = call_model(&mut db, &resumed)?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &resumed, invocation)?));
    assert_eq!(roles(&db, &resumed)?, [Role::User, Role::Assistant]);
    let repairs = db.repairs(parent)?;
    assert_eq!(repairs.len(), 1);
    assert!(!repairs[0].from_start);
    Ok(())
}

#[test]
fn learning_from_notes_that_changed_meanwhile_publishes_nothing() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    db.set_learning(ws, Some(protocol::LearningMode::On), None)?;
    let (_, execution) = start(&mut db, ws, "our staging host is called marlin", 1)?;
    let (invocation, _) = call_model(&mut db, &execution)?;
    finish_with(&mut db, &execution, invocation)?;
    let job = db.next_learn_job()?.ok_or("nothing queued")?;
    note(
        &mut db,
        ws,
        "Staging runs on tuna now",
        Urgency::Knowledge,
        2,
    )?;
    let found = [Candidate {
        kind: MemoryKind::Fact,
        content: "The staging host is marlin".to_owned(),
        quote: "staging host is called marlin".to_owned(),
        topics: Vec::new(),
        replaces: None,
    }];
    assert_eq!(db.publish_learned(&job, &found)?, Published::Stale);
    let notes = db.memories(ws, None, false, 100)?;
    assert!(!notes.iter().any(|n| n.content.contains("host is marlin")
        && n.status == MemoryStatus::Current
        && n.kind == MemoryKind::Fact));
    Ok(())
}

#[test]
fn a_decision_arriving_mid_batch_is_sent_after_every_result_in_call_order() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (_, execution) = start(&mut db, ws, "read", 1)?;
    let (invocation, _) = call_model(&mut db, &execution)?;
    let calls: Vec<ToolCall> = (0..3)
        .map(|n| ToolCall {
            id: format!("r{n}"),
            name: "read_file".to_owned(),
            arguments: serde_json::json!({ "path": format!("f{n}") }),
            origin: None,
            extra: None,
        })
        .collect();
    let mut operations = Vec::new();
    db.record_tool_turn(&execution, invocation, &answer("", calls.clone()))?;
    for call in &calls {
        let record = db.begin_tool(&execution, invocation, call, Effect::ReadOnly)?;
        operations.push(record.id);
    }
    for n in [2, 1, 0] {
        db.finish_tool(&execution, operations[n], &calls[n].id, true, "text")?;
    }
    note(&mut db, ws, "We answer in French", Urgency::Decision, 2)?;
    let mut sent = Vec::new();
    db.begin_invocation(&execution, usize::MAX, |snapshot| {
        let shape = crate::context::Shape {
            reply: None,
            tight: 0,
            appends: true,
        };
        let config = &execution.config;
        let (request, record, blocks, folds) =
            crate::context::build(config, execution.run, snapshot, Vec::new(), shape)?;
        sent = request
            .messages
            .iter()
            .map(|m| m.tool_call_id.clone().unwrap_or(format!("{:?}", m.role)))
            .collect();
        let record = serde_json::to_string(&record).map_err(|e| e.to_string())?;
        Ok(((), record, blocks, folds))
    })?;
    assert_eq!(
        sent,
        ["System", "User", "Assistant", "r0", "r1", "r2", "User"]
    );
    Ok(())
}

fn goal(db: &mut Db, ws: WorkspaceId, text: &str, id: u128) -> Outcome<Execution> {
    let budget = protocol::Budget {
        tokens: 1_000_000,
        calls: None,
        active_secs: 6_000,
        deadline: None,
        helpers: 1,
        review: false,
        grows: false,
    };
    let main = AgentName::main();
    let (run, _) = db.submit_with(ws, &main, &task(text)?, request(id), Some(&budget), None)?;
    Ok(db.claim(run)?.ok_or("not claimed")?)
}

#[test]
fn a_new_note_sharing_words_with_a_goal_is_told_to_it_without_starting_over() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let plain = Urgency::Knowledge;
    for n in 0..6 {
        let text = format!("The release branch is kept stable by check {n}");
        note(&mut db, ws, &text, plain, 100 + n)?;
    }
    let execution = goal(&mut db, ws, "prepare the release branch", 2)?;
    let (first, before) = call_model(&mut db, &execution)?;
    step(&mut db, &execution, first, "a")?;

    note(&mut db, ws, "The release branch party", plain, 3)?;
    let (second, shown) = call_model(&mut db, &execution)?;
    assert_eq!(shown[..before.len()], before[..]);
    assert!(shown.last().is_some_and(|n| n.contains("party")));
    assert_eq!(roles(&db, &execution)?.len(), 3);

    note(&mut db, ws, "The release branch cake", plain, 4)?;
    let remember = call("remember", serde_json::json!({}));
    db.record_tool_turn(&execution, second, &answer("", vec![remember.clone()]))?;
    let operation = db.begin_tool(&execution, second, &remember, Effect::Internal)?;
    assert!(matches!(
        db.authorize(&execution, operation.id, "remember")?,
        Authorization::Allowed
    ));
    db.finish_tool(&execution, operation.id, &remember.id, true, "noted")?;
    let (third, shown) = call_model(&mut db, &execution)?;
    assert!(shown.last().is_some_and(|n| n.contains("cake")));

    note(&mut db, ws, "The release branch song", plain, 5)?;
    assert_eq!(
        finish_with(&mut db, &execution, third)?,
        Committed::Continue
    );
    let (fourth, shown) = call_model(&mut db, &execution)?;
    assert!(shown.last().is_some_and(|n| n.contains("song")));
    assert_eq!(
        finish_with(&mut db, &execution, fourth)?,
        Committed::Accepted
    );
    assert!(db.repairs(execution.run)?.is_empty());
    Ok(())
}

#[test]
fn a_goal_still_starts_over_for_a_used_note_or_a_late_rule() -> Outcome {
    for rule in [false, true] {
        let (_temp, _lock, mut db, ws) = configured()?;
        let plain = Urgency::Knowledge;
        let used = note(&mut db, ws, "The release branch is stable", plain, 1)?;
        let other = note(&mut db, ws, "Lunch is at noon", plain, 9)?;
        let execution = goal(&mut db, ws, "prepare the release branch", 2)?;
        let (first, _) = call_model(&mut db, &execution)?;
        step(&mut db, &execution, first, "a")?;
        let (second, _) = call_model(&mut db, &execution)?;
        note(&mut db, ws, "The release branch party", plain, 3)?;
        if rule {
            note(&mut db, ws, "Never touch the release", Urgency::Rule, 4)?;
            assert!(outdated(finish_with(&mut db, &execution, second)?));
        } else {
            correct(&mut db, ws, used, 1, "The release branch is main")?;
            assert!(outdated(finish_with(&mut db, &execution, second)?));
            let (third, _) = call_model(&mut db, &execution)?;
            correct(&mut db, ws, other, 1, "The release branch is closed")?;
            assert!(outdated(finish_with(&mut db, &execution, third)?));
        }
        assert_eq!(roles(&db, &execution)?, [Role::User]);
    }
    Ok(())
}

#[test]
fn a_conversation_is_offered_the_same_tools_before_and_after_it_has_memory() -> Outcome {
    let (_temp, _lock, mut db, workspace) = super::configured()?;
    let offered = |db: &mut Db, asked: &str, id: u128| -> Outcome<Vec<Tool>> {
        let asked = TaskText::try_from(asked.to_owned())?;
        let (run, _) = db.submit(workspace, &AgentName::main(), &asked, request(id))?;
        let execution = db.claim(run)?.ok_or("not claimed")?;
        let tools = db.offered(&execution)?.0;
        db.cancel(run)?;
        Ok(tools)
    };
    let first = offered(&mut db, "summarise https://example.com/notes", 1)?;
    note(
        &mut db,
        workspace,
        "we ship on Fridays",
        Urgency::Knowledge,
        2,
    )?;
    let second = offered(&mut db, "and the next step?", 3)?;
    assert_eq!(first, second);
    assert!(first.contains(&Tool::RecallMemory) && first.contains(&Tool::WebFetch));
    Ok(())
}
