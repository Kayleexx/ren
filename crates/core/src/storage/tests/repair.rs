use super::context::{call_model, correct, draft, finish_with, outdated, roles};
use super::*;
use protocol::{MemoryId, Permission, StepAction, Urgency};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

const BRANCHES: [(&str, &str, &str); 3] = [
    ("sora", "document storage", "storage runs on PostgreSQL"),
    (
        "mori",
        "document authentication",
        "authentication uses signed tokens",
    ),
    ("nami", "document networking", "networking uses plain tcp"),
];

pub(super) struct Workload {
    pub(super) ws: WorkspaceId,
    pub(super) parent: RunId,
    pub(super) facts: Vec<MemoryId>,
    pub(super) resumed: Execution,
    pub(super) synthesis: InvocationId,
}

fn delegations() -> Vec<ToolCall> {
    BRANCHES
        .iter()
        .enumerate()
        .map(|(n, (agent, task, _))| ToolCall {
            id: format!("c{n}"),
            ..call(
                "delegate",
                serde_json::json!({ "agent": agent, "task": task }),
            )
        })
        .collect()
}

fn answered_branches(db: &mut Database, parent: RunId) -> Outcome<()> {
    for child in db.inspect_run(parent)?.children {
        let helper = db.claim(child.id)?.ok_or("helper not claimed")?;
        let (invocation, _) = call_model(db, &helper)?;
        assert_eq!(finish_with(db, &helper, invocation)?, Committed::Accepted);
    }
    Ok(())
}

pub(super) fn workload(db: &mut Database, ws: WorkspaceId) -> Outcome<Workload> {
    workload_with(db, ws, false)
}

fn workload_with(db: &mut Database, ws: WorkspaceId, graph: bool) -> Outcome<Workload> {
    db.set_permission(ws, &AgentName::main(), "delegate", Permission::Allow)?;
    if graph {
        db.set_permission(ws, &AgentName::main(), "shared_memory", Permission::Allow)?;
    }
    let mut facts = Vec::new();
    for (n, (agent, _, fact)) in BRANCHES.iter().enumerate() {
        another(db, ws, agent, 100 + n as u128).map_err(|e| e.to_string())?;
        let structured = [
            "graph: storage | primary_store | postgres=PostgreSQL",
            "graph: authentication | uses | tokens=Signed tokens",
            "graph: networking | uses | tcp=TCP",
        ];
        let owned = if graph {
            db.set_permission(ws, &name(agent)?, "shared_memory", Permission::Allow)?;
            draft(structured[n], Urgency::Knowledge, None)?
        } else {
            draft(fact, Urgency::Knowledge, Some(agent))?
        };
        facts.push(db.remember(ws, &owned, request(10 + n as u128))?.id);
    }
    if graph {
        assert!(db.project_connections()?);
    }
    let (parent, _) = db.submit(
        ws,
        &AgentName::main(),
        &task("write the guide")?,
        request(1),
    )?;
    let asked = delegations();
    let calls: Vec<(&ToolCall, Effect)> = asked.iter().map(|c| (c, Effect::Internal)).collect();
    let (execution, operations) = turn(db, parent, &calls).map_err(|e| e.to_string())?;
    for (n, operation) in operations.iter().enumerate() {
        let (agent, task, _) = BRANCHES[n];
        assert_eq!(
            db.authorize(&execution, *operation, "delegate")?,
            Authorization::Allowed
        );
        db.delegate(&execution, *operation, &to_helper(agent, task))??;
    }
    assert!(db.suspend(&execution)?);
    answered_branches(db, parent)?;
    let resumed = db.claim(parent)?.ok_or("parent not resumed")?;
    let (synthesis, _) = call_model(db, &resumed)?;
    Ok(Workload {
        ws,
        parent,
        facts,
        resumed,
        synthesis,
    })
}

#[test]
fn graph_repairs_only_the_affected_helper_when_projection_is_behind() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload_with(&mut db, ws, true)?;
    correct(
        &mut db,
        ws,
        w.facts[0],
        1,
        "graph: storage | primary_store | sqlite=SQLite",
    )?;
    assert!(db.connections_pending()?);
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    assert_eq!(
        helper_actions(&db, w.parent)?,
        [StepAction::Redone, StepAction::Kept, StepAction::Kept]
    );
    assert!(!db.repairs(w.parent)?[0].from_start);
    Ok(())
}

fn helper_actions(db: &Database, parent: RunId) -> Outcome<Vec<StepAction>> {
    let repairs = db.repairs(parent)?;
    let last = repairs.last().ok_or("no repair recorded")?;
    Ok(last
        .steps
        .iter()
        .filter(|step| step.kind == "helper")
        .map(|step| step.action)
        .collect())
}

fn children(db: &Database, parent: RunId) -> Outcome<usize> {
    Ok(count(
        db,
        &format!("SELECT count(*) FROM runs WHERE parent_run = '{parent}'"),
    )? as usize)
}

#[test]
fn only_the_branch_whose_knowledge_changed_is_redone() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;

    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    assert_eq!(
        roles(&db, &w.resumed)?,
        [Role::User, Role::Assistant, Role::Tool, Role::Tool,]
    );
    assert_eq!(
        helper_actions(&db, w.parent)?,
        [StepAction::Redone, StepAction::Kept, StepAction::Kept]
    );
    let repairs = db.repairs(w.parent)?;
    assert!(!repairs[0].from_start);
    assert_eq!(repairs[0].kept_calls, 3);
    assert_eq!(repairs[0].dropped_calls, 2);
    assert_eq!(repairs[0].changed, ["storage runs on SQLite"]);

    let resumed = w.resumed.clone();
    let history = db.transcript(&resumed, usize::MAX)?;
    let pending: Vec<&str> = history
        .iter()
        .filter(|e| e.message.role == Role::Assistant)
        .flat_map(|e| e.message.tool_calls.iter().map(|c| c.id.as_str()))
        .collect();
    assert_eq!(pending, ["c0", "c1", "c2"]);

    let redo = db.begin_tool(
        &resumed,
        history[1].invocation.ok_or("no invocation")?,
        &delegations()[0],
        Effect::Internal,
    )?;
    assert_eq!(redo.status, protocol::state::OperationState::Intent);
    assert_eq!(
        db.authorize(&resumed, redo.id, "delegate")?,
        Authorization::Allowed
    );
    db.delegate(&resumed, redo.id, &to_helper("sora", "document storage"))??;
    assert!(db.suspend(&resumed)?);
    assert_eq!(children(&db, w.parent)?, 4);
    let fresh: Vec<_> = db
        .inspect_run(w.parent)?
        .children
        .into_iter()
        .filter(|c| c.status == RunState::Queued)
        .collect();
    assert_eq!(fresh.len(), 1);
    assert_eq!(fresh[0].agent.as_str(), "sora");
    Ok(())
}

#[test]
fn a_branch_that_read_a_changed_note_is_found_through_its_own_helper() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    another(&mut db, ws, "sora", 100).map_err(|e| e.to_string())?;
    another(&mut db, ws, "mori", 101).map_err(|e| e.to_string())?;
    db.set_permission(ws, &AgentName::main(), "delegate", Permission::Allow)?;
    db.set_permission(ws, &name("sora")?, "delegate", Permission::Allow)?;
    let deep = db
        .remember(
            ws,
            &draft("the limit is 10", Urgency::Knowledge, Some("mori"))?,
            request(2),
        )?
        .id;
    let (parent, _) = db.submit(ws, &AgentName::main(), &task("ask sora")?, request(1))?;
    let outer = call("delegate", serde_json::json!({}));
    let (execution, operations) =
        turn(&mut db, parent, &[(&outer, Effect::Internal)]).map_err(|e| e.to_string())?;
    db.delegate(
        &execution,
        operations[0],
        &to_helper("sora", "ask mori the limit"),
    )??;
    db.suspend(&execution)?;
    let middle = db.inspect_run(parent)?.children[0].id;

    let helper = db.claim(middle)?.ok_or("no helper")?;
    let (invocation, _) = call_model(&mut db, &helper)?;
    let inner = call("delegate", serde_json::json!({}));
    db.record_tool_turn(&helper, invocation, &answer("", vec![inner.clone()]))?;
    let inner_operation = db.begin_tool(&helper, invocation, &inner, Effect::Internal)?;
    db.delegate(
        &helper,
        inner_operation.id,
        &to_helper("mori", "what is the limit"),
    )??;
    db.suspend(&helper)?;
    let grandchild = db.inspect_run(middle)?.children[0].id;
    let leaf = db.claim(grandchild)?.ok_or("no leaf")?;
    let (invocation, _) = call_model(&mut db, &leaf)?;
    assert_eq!(
        finish_with(&mut db, &leaf, invocation)?,
        Committed::Accepted
    );
    let helper = db.claim(middle)?.ok_or("no helper")?;
    let (invocation, _) = call_model(&mut db, &helper)?;
    assert_eq!(
        finish_with(&mut db, &helper, invocation)?,
        Committed::Accepted
    );

    let resumed = db.claim(parent)?.ok_or("not resumed")?;
    let (synthesis, _) = call_model(&mut db, &resumed)?;
    correct(&mut db, ws, deep, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &resumed, synthesis)?));
    assert_eq!(helper_actions(&db, parent)?, [StepAction::Redone]);
    Ok(())
}

#[test]
fn a_change_that_could_reach_every_branch_redoes_every_branch_honestly() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    db.remember(
        w.ws,
        &draft(
            "document storage authentication networking in one place",
            Urgency::Rule,
            None,
        )?,
        request(50),
    )?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    assert_eq!(
        helper_actions(&db, w.parent)?,
        [StepAction::Redone, StepAction::Redone, StepAction::Redone]
    );
    Ok(())
}

#[test]
fn a_note_nobody_could_have_found_keeps_every_branch() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    db.remember(
        w.ws,
        &draft("Lunch is at noon", Urgency::Knowledge, None)?,
        request(50),
    )?;
    assert_eq!(
        finish_with(&mut db, &w.resumed, w.synthesis)?,
        Committed::Accepted
    );
    assert!(db.repairs(w.parent)?.is_empty());
    assert_eq!(children(&db, w.parent)?, 3);
    Ok(())
}

#[test]
fn two_changes_before_the_boundary_are_one_repair() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;
    correct(&mut db, w.ws, w.facts[2], 1, "networking uses quic")?;
    correct(
        &mut db,
        w.ws,
        w.facts[0],
        2,
        "storage runs on SQLite in WAL mode",
    )?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    let repairs = db.repairs(w.parent)?;
    assert_eq!(repairs.len(), 1);
    assert_eq!(
        helper_actions(&db, w.parent)?,
        [StepAction::Redone, StepAction::Kept, StepAction::Redone]
    );
    Ok(())
}

#[test]
fn one_repair_settles_one_change() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[1], 1, "authentication uses sessions")?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    let (again, _) = call_model_after_repair(&mut db, &w.resumed)?;
    assert!(again.is_some());
    assert_eq!(db.repairs(w.parent)?.len(), 1);
    Ok(())
}

fn call_model_after_repair(
    db: &mut Database,
    execution: &Execution,
) -> Outcome<(Option<InvocationId>, ())> {
    let begun = db.begin_invocation(execution, usize::MAX, |_| {
        Ok(((), "{}".to_owned(), Vec::new(), Vec::new()))
    })?;
    Ok((
        match begun {
            Begin::Ready(id, ()) => Some(id),
            Begin::Ended | Begin::Repaired | Begin::Stopped(_) => None,
        },
        (),
    ))
}

#[test]
fn a_search_is_redone_only_when_its_topic_changed() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (run, execution) = super::context::start(&mut db, ws, "go", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, first, &search, Effect::ReadOnly)?;
    db.recall_tool(
        &execution,
        operation.id,
        &search.id,
        "limit",
        Some("storage"),
    )?;
    let (second, _) = call_model(&mut db, &execution)?;

    let mut elsewhere = draft("the limit is 5", Urgency::Knowledge, Some("main"))?;
    elsewhere.topics = vec!["network".to_owned()];
    db.remember(ws, &elsewhere, request(2))?;
    assert_eq!(
        finish_with(&mut db, &execution, second)?,
        Committed::Accepted
    );
    assert!(db.repairs(run)?.is_empty());
    Ok(())
}

#[test]
fn a_search_notices_a_note_that_now_answers_it() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (run, execution) = super::context::start(&mut db, ws, "go", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, first, &search, Effect::ReadOnly)?;
    db.recall_tool(&execution, operation.id, &search.id, "limit", None)?;
    let (second, _) = call_model(&mut db, &execution)?;

    let mut better = draft("the limit is 5", Urgency::Knowledge, Some("main"))?;
    better.topics = vec!["network".to_owned()];
    db.remember(ws, &better, request(2))?;
    assert!(outdated(finish_with(&mut db, &execution, second)?));
    let repairs = db.repairs(run)?;
    assert!(!repairs[0].from_start);
    assert_eq!(roles(&db, &execution)?, [Role::User, Role::Assistant]);
    Ok(())
}

#[test]
fn a_redone_call_keeps_a_once_only_approval_unless_the_tool_is_now_denied() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    another(&mut db, ws, "sora", 100).map_err(|e| e.to_string())?;
    let fact = db
        .remember(
            ws,
            &draft("the limit is 10", Urgency::Knowledge, Some("sora"))?,
            request(2),
        )?
        .id;
    let (parent, _) = db.submit(ws, &AgentName::main(), &task("ask sora")?, request(1))?;
    let ask = call("delegate", serde_json::json!({}));
    let (execution, operations) =
        turn(&mut db, parent, &[(&ask, Effect::Internal)]).map_err(|e| e.to_string())?;
    assert_eq!(
        db.authorize(&execution, operations[0], "delegate")?,
        Authorization::Asked
    );
    db.suspend(&execution)?;
    db.decide(operations[0], Decision::AllowOnce)?;
    let execution = db.claim(parent)?.ok_or("not resumed")?;
    assert_eq!(
        db.authorize(&execution, operations[0], "delegate")?,
        Authorization::Allowed
    );
    db.delegate(
        &execution,
        operations[0],
        &to_helper("sora", "what is the limit"),
    )??;
    db.suspend(&execution)?;
    answered_branches(&mut db, parent)?;

    let resumed = db.claim(parent)?.ok_or("not resumed")?;
    let (synthesis, _) = call_model(&mut db, &resumed)?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &resumed, synthesis)?));

    let history = db.transcript(&resumed, usize::MAX)?;
    let invocation = history[1].invocation.ok_or("no invocation")?;
    let again = db.begin_tool(&resumed, invocation, &ask, Effect::Internal)?;
    assert_eq!(
        db.authorize(&resumed, again.id, "delegate")?,
        Authorization::Allowed
    );
    db.set_permission(ws, &AgentName::main(), "delegate", Permission::Deny)?;
    assert!(matches!(
        db.authorize(&resumed, again.id, "delegate")?,
        Authorization::Revoked | Authorization::Denied
    ));
    Ok(())
}

#[test]
fn work_after_an_outside_action_is_never_repeated_but_work_before_it_is_kept() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = db
        .remember(
            ws,
            &draft("the limit is 10", Urgency::Knowledge, Some("main"))?,
            request(2),
        )?
        .id;
    let (run, execution) = super::context::start(&mut db, ws, "go", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, first, &search, Effect::ReadOnly)?;
    db.recall_tool(&execution, operation.id, &search.id, "limit", None)?;
    let (second, _) = call_model(&mut db, &execution)?;
    let send = call("send", serde_json::json!({}));
    db.record_tool_turn(&execution, second, &answer("", vec![send.clone()]))?;
    let sent = db.begin_tool(&execution, second, &send, Effect::External)?;
    db.finish_tool(&execution, sent.id, &send.id, true, "sent")?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;

    let (_, _) = call_model_after_repair(&mut db, &execution)?;
    let report = db.inspect_run(run)?;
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
fn an_outside_action_before_the_boundary_does_not_block_the_repair() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = db
        .remember(
            ws,
            &draft("the limit is 10", Urgency::Knowledge, Some("main"))?,
            request(2),
        )?
        .id;
    let (run, execution) = super::context::start(&mut db, ws, "go", 1)?;
    let (first, _) = call_model(&mut db, &execution)?;
    let send = call("send", serde_json::json!({}));
    db.record_tool_turn(&execution, first, &answer("", vec![send.clone()]))?;
    let sent = db.begin_tool(&execution, first, &send, Effect::External)?;
    db.finish_tool(&execution, sent.id, &send.id, true, "sent")?;
    let (second, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, second, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, second, &search, Effect::ReadOnly)?;
    db.recall_tool(&execution, operation.id, &search.id, "limit", None)?;
    let (third, _) = call_model(&mut db, &execution)?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &execution, third)?));
    assert_eq!(db.inspect_run(run)?.run.status, RunState::Running);
    assert_eq!(
        roles(&db, &execution)?,
        [Role::User, Role::Assistant, Role::Tool, Role::Assistant]
    );
    Ok(())
}

#[test]
fn a_repair_survives_a_crash_and_resumes_from_the_boundary() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    db.recover()?;
    let resumed = db.claim(w.parent)?.ok_or("not recovered")?;
    let history = db.transcript(&resumed, usize::MAX)?;
    assert_eq!(history.len(), 4);
    assert_eq!(db.repairs(w.parent)?.len(), 1);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM tool_operations WHERE tool = 'delegate' AND superseded = 0"
        )?,
        2
    );
    Ok(())
}

#[test]
fn cancelling_after_a_repair_leaves_nothing_running() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    db.cancel(w.parent)?;
    assert_eq!(db.inspect_run(w.parent)?.run.status, RunState::Cancelled);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM runs WHERE status IN ('queued', 'running', 'waiting')"
        )?,
        0
    );
    Ok(())
}

#[test]
fn a_file_that_changed_names_the_helper_that_read_it() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let w = workload(&mut db, ws)?;
    let operations = db.observations(w.parent)?;
    assert!(operations.is_empty());
    let delegated: Vec<String> = {
        let mut statement = db
            .connection
            .prepare("SELECT id FROM tool_operations WHERE tool = 'delegate' ORDER BY rowid")?;
        statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<_, _>>()?
    };
    let target: OperationId = delegated[1].parse().map_err(|_| "bad id")?;
    db.start_over(
        &w.resumed,
        w.synthesis,
        &answer("guide", Vec::new()),
        &[Owner::Operation(target)],
    )?;
    assert_eq!(
        helper_actions(&db, w.parent)?,
        [StepAction::Kept, StepAction::Redone, StepAction::Kept]
    );
    Ok(())
}

#[test]
fn the_coarser_baselines_start_over_for_a_change_nobody_needed() -> Outcome {
    for mode in [Repair::Restart, Repair::Scope] {
        let (_temp, _lock, mut db, ws) = configured()?;
        db.set_repair(mode);
        let w = workload(&mut db, ws)?;
        correct(&mut db, w.ws, w.facts[0], 1, "storage runs on SQLite")?;
        assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
        let repairs = db.repairs(w.parent)?;
        assert!(repairs[0].from_start, "{mode:?}");
        assert_eq!(roles(&db, &w.resumed)?, [Role::User], "{mode:?}");
    }
    let (_temp, _lock, mut db, ws) = configured()?;
    db.set_repair(Repair::Restart);
    let w = workload(&mut db, ws)?;
    db.remember(
        w.ws,
        &draft("Lunch is at noon", Urgency::Knowledge, Some("nami"))?,
        request(50),
    )?;
    assert!(outdated(finish_with(&mut db, &w.resumed, w.synthesis)?));
    Ok(())
}

fn noted(db: &mut Database, execution: &Execution, id: &str, content: &str) -> Outcome {
    let (invocation, _) = call_model(db, execution)?;
    let remember = ToolCall {
        id: id.to_owned(),
        ..call("remember", serde_json::json!({ "content": content }))
    };
    db.record_tool_turn(execution, invocation, &answer("", vec![remember.clone()]))?;
    let operation = db.begin_tool(execution, invocation, &remember, Effect::Internal)?;
    db.remember_tool(
        execution,
        operation.id,
        &remember.id,
        protocol::MemoryKind::Fact,
        content,
        &[],
    )?;
    Ok(())
}

#[test]
fn a_note_written_by_a_discarded_step_is_no_longer_current() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let fact = db
        .remember(
            ws,
            &draft("the limit is 10", Urgency::Knowledge, Some("main"))?,
            request(2),
        )?
        .id;
    let (run, execution) = super::context::start(
        &mut db,
        ws,
        "the task is about quotas. requests stop at 10",
        1,
    )?;
    noted(&mut db, &execution, "before", "the task is about quotas")?;
    let (searching, _) = call_model(&mut db, &execution)?;
    let search = call("recall_memory", serde_json::json!({}));
    db.record_tool_turn(&execution, searching, &answer("", vec![search.clone()]))?;
    let operation = db.begin_tool(&execution, searching, &search, Effect::ReadOnly)?;
    db.recall_tool(&execution, operation.id, &search.id, "limit", None)?;
    noted(&mut db, &execution, "after", "requests stop at 10")?;
    let (last, _) = call_model(&mut db, &execution)?;
    correct(&mut db, ws, fact, 1, "the limit is 20")?;
    assert!(outdated(finish_with(&mut db, &execution, last)?));
    assert_eq!(db.repairs(run)?.len(), 1);
    let status = |text: &str| {
        count(
            &db,
            &format!(
                "SELECT count(*) FROM memories WHERE content = '{text}' AND status = 'current'"
            ),
        )
    };
    assert_eq!(status("the task is about quotas")?, 1);
    assert_eq!(status("requests stop at 10")?, 0);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM memories WHERE content = 'requests stop at 10'
             AND status = 'proposed' AND revision = 2"
        )?,
        1
    );
    Ok(())
}

#[test]
fn a_call_without_reported_usage_counts_as_unknown_and_still_fills_the_budget() -> Outcome {
    let (_temp, _lock, mut db, ws) = configured()?;
    let (run, execution) = super::context::start(&mut db, ws, "go", 1)?;
    let begun = db.begin_invocation(&execution, usize::MAX, |_| {
        let block = crate::storage::snapshot::Block {
            kind: "request",
            source: String::new(),
            revision: 0,
            tokens: 400,
            why: "the request",
            after_seq: None,
        };
        Ok(((), "{}".to_owned(), vec![block], Vec::new()))
    })?;
    let Begin::Ready(invocation, ()) = begun else {
        return Err("not ready".into());
    };
    db.complete(&execution, invocation, &answer("done", Vec::new()))?;
    let spent = db.spend(run)?;
    assert_eq!((spent.model_calls, spent.unreported_calls), (1, 1));
    assert_eq!(spent.tokens, 0);
    let budget =
        db.write(|tx| super::super::budget::spent(tx, super::super::budget::Scope::Tree(run)))?;
    assert!(budget.tokens >= 400);
    Ok(())
}
