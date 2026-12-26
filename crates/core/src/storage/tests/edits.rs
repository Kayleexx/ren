use super::*;
use crate::{
    storage::{Gate, ToolRequest},
    tool::{Change, Staged},
};

type Outcome = Result<(), Box<dyn std::error::Error>>;

fn staged(path: &str) -> Staged {
    Staged {
        change: Change {
            path: path.to_owned(),
            at: 0,
            old: String::new(),
            new: "x\n".to_owned(),
            before: None,
            after: "00".to_owned(),
        },
        first: 1,
        diff: "+x\n".to_owned(),
        added: 1,
        removed: 0,
        risk: None,
    }
}

fn ask(
    db: &mut Database,
    execution: &Execution,
    path: &str,
    bypass: bool,
) -> Result<Gate, Box<dyn std::error::Error>> {
    let mut asked = call("create_file", serde_json::json!({ "path": path }));
    asked.id = path.to_owned();
    let invocation = begin(db, execution)?.ok_or("revoked")?;
    db.record_tool_turn(execution, invocation, &answer("", vec![asked.clone()]))?;
    let request = ToolRequest {
        call: asked,
        tool: Some("create_file"),
        effect: Effect::ReadOnly,
        refusal: None,
        edit: Some(Box::new(staged(path))),
        bypass,
    };
    let gates = db.admit(execution, invocation, vec![request], 4)?;
    Ok(*gates.first().ok_or("no gate")?)
}

fn why(db: &Database, execution: &Execution) -> Result<String, Box<dyn std::error::Error>> {
    let last = db.transcript(execution, usize::MAX)?.pop();
    Ok(last.ok_or("nothing said")?.message.content)
}

fn auto(db: &mut Database, workspace: WorkspaceId) -> Outcome {
    let main = AgentName::main();
    db.set_permission(workspace, &main, "edit_files", Permission::Allow)?;
    Ok(())
}

fn started(
    db: &mut Database,
    workspace: WorkspaceId,
    id: u128,
) -> Result<Execution, Box<dyn std::error::Error>> {
    let (run, _) = db.submit(workspace, &AgentName::main(), &task("go")?, request(id))?;
    Ok(db.claim(run)?.ok_or("not claimed")?)
}

#[test]
fn a_check_that_runs_by_itself_never_changes_files_in_any_mode() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    auto(&mut db, workspace)?;
    let execution = started(&mut db, workspace, 1)?;
    assert!(db.offered(&execution)?.0.contains(&Tool::EditFile));
    db.connection.execute(
        "INSERT INTO auto_redos VALUES (?1, 1)",
        [execution.run.to_string()],
    )?;
    assert!(!db.offered(&execution)?.0.iter().any(|tool| tool.edits()));
    assert_eq!(ask(&mut db, &execution, "a.rs", true)?, Gate::Refused);
    assert!(why(&db, &execution)?.contains("only reads"));
    Ok(())
}

#[test]
fn auto_asks_again_once_the_task_has_read_web_pages() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    auto(&mut db, workspace)?;
    let execution = started(&mut db, workspace, 1)?;
    let Gate::Run(_) = ask(&mut db, &execution, "a.rs", false)? else {
        return Err("auto asked".into());
    };
    db.connection.execute(
        "INSERT INTO tool_operations (id, task_id, tool, arguments_json, status, created_at, effect)
         VALUES ('w', ?1, 'web_fetch', '{}', 'succeeded', 1, 'read_only')",
        [execution.task.to_string()],
    )?;
    assert_eq!(ask(&mut db, &execution, "b.rs", false)?, Gate::Asked);
    let question = db.inspect_run(execution.run)?.approvals.remove(0);
    let risk = question.edit.and_then(|edit| edit.risk);
    assert_eq!(risk.as_deref(), Some("this task has read web pages"));
    Ok(())
}

#[test]
fn auto_asks_again_after_twenty_files_in_one_task() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    auto(&mut db, workspace)?;
    let execution = started(&mut db, workspace, 1)?;
    for n in 0..20 {
        let Gate::Run(operation) = ask(&mut db, &execution, &format!("f{n}.rs"), false)? else {
            return Err("auto asked".into());
        };
        db.start_edit(&execution, operation)?;
        db.settle_edit(operation, Ok(()))?;
    }
    let again = ask(&mut db, &execution, "f3.rs", false)?;
    assert!(matches!(again, Gate::Run(_)), "one of the same files");
    assert_eq!(ask(&mut db, &execution, "f20.rs", false)?, Gate::Asked);
    Ok(())
}

#[test]
fn a_continued_task_asks_even_while_bypass_is_on() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let first = started(&mut db, workspace, 1)?;
    let gate = ask(&mut db, &first, "Cargo.toml", true)?;
    assert!(matches!(gate, Gate::Run(_)));
    db.cancel(first.run)?;
    let (next, _) = db.continue_run(first.run, request(2))?;
    let next = db.claim(next)?.ok_or("not claimed")?;
    assert_eq!(ask(&mut db, &next, "Cargo.toml", true)?, Gate::Asked);
    Ok(())
}

#[test]
fn a_change_written_as_the_task_was_stopped_can_still_be_undone() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let execution = started(&mut db, workspace, 1)?;
    let Gate::Run(operation) = ask(&mut db, &execution, "a.rs", true)? else {
        return Err("asked".into());
    };
    db.start_edit(&execution, operation)?;
    db.cancel(execution.run)?;
    assert!(db.undoable(execution.run).is_err());
    db.settle_edit(operation, Ok(()))?;
    assert_eq!(db.undoable(execution.run)?.len(), 1);
    assert_eq!(db.run(execution.run)?.status, RunState::Cancelled);
    assert!(db.start_edit(&execution, operation).is_err(), "once only");
    Ok(())
}

#[test]
fn an_unclear_change_after_a_crash_is_left_for_the_user_to_say() -> Outcome {
    let (_temp, _lock, mut db, workspace, clock) = timed()?;
    let execution = started(&mut db, workspace, 1)?;
    assert_eq!(ask(&mut db, &execution, "a.rs", false)?, Gate::Asked);
    assert!(db.suspend(&execution)?);
    let question = db.inspect_run(execution.run)?.approvals.remove(0);
    db.decide(question.operation, Decision::AllowOnce)?;
    let execution = db.claim(execution.run)?.ok_or("not claimed")?;
    db.start_edit(&execution, question.operation)?;
    clock.set(Timestamp(10_000_000));
    assert!(db.claim(execution.run)?.is_none(), "it waits for the user");
    let question = db.inspect_run(execution.run)?.approvals.remove(0);
    assert_eq!(question.kind, protocol::ApprovalKind::Outcome);
    db.decide(question.operation, Decision::Happened)?;
    assert_eq!(db.edits_of(execution.run)?.len(), 1);
    assert!(db.claim(execution.run)?.is_some());
    Ok(())
}

#[test]
fn a_goal_approved_with_its_edits_asks_only_about_risky_ones() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let approve = |db: &mut Database,
                   edits: bool,
                   id: u128|
     -> Result<Execution, Box<dyn std::error::Error>> {
        let model = protocol::ModelSettings::Mock {
            script: "/s".into(),
        };
        let budget = protocol::Budget {
            edits,
            ..protocol::Preset::Quick.budget(&model)
        };
        let goal = Some(budget);
        let (run, _) = db.submit_with(
            workspace,
            &AgentName::main(),
            &task("go")?,
            request(id),
            goal.as_ref(),
            None,
        )?;
        Ok(db.claim(run)?.ok_or("not claimed")?)
    };
    let covered = approve(&mut db, true, 1)?;
    assert!(matches!(
        ask(&mut db, &covered, "a.rs", false)?,
        Gate::Run(_)
    ));
    assert!(matches!(
        ask(&mut db, &covered, "b.rs", false)?,
        Gate::Run(_)
    ));
    for n in 0..20 {
        let Gate::Run(operation) = ask(&mut db, &covered, &format!("f{n}.rs"), false)? else {
            return Err("asked too early".into());
        };
        db.start_edit(&covered, operation)?;
        db.settle_edit(operation, Ok(()))?;
    }
    assert_eq!(ask(&mut db, &covered, "last.rs", false)?, Gate::Asked);
    Ok(())
}

#[test]
fn a_failed_edit_keeps_its_reason_and_its_file_name() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let execution = started(&mut db, workspace, 1)?;
    let long = "x".repeat(400);
    let mut asked = call(
        "create_file",
        serde_json::json!({ "content": long, "path": "a.rs" }),
    );
    asked.id = "a".to_owned();
    let invocation = begin(&mut db, &execution)?.ok_or("revoked")?;
    db.record_tool_turn(&execution, invocation, &answer("", vec![asked.clone()]))?;
    let request = ToolRequest {
        call: asked,
        tool: Some("create_file"),
        effect: Effect::ReadOnly,
        refusal: None,
        edit: Some(Box::new(staged("a.rs"))),
        bypass: true,
    };
    let gates = db.admit(&execution, invocation, vec![request], 4)?;
    let Some(Gate::Run(operation)) = gates.first() else {
        return Err("asked".into());
    };
    db.start_edit(&execution, *operation)?;
    db.settle_edit(*operation, Err("the file is read-only".to_owned()))?;

    let messages = db.conversation(workspace, &AgentName::main())?;
    let failed: Vec<_> = messages
        .iter()
        .flat_map(|message| &message.failed)
        .collect();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].why, "nothing was changed: the file is read-only");
    let report = db.inspect_run(execution.run)?;
    let step = report
        .steps
        .iter()
        .find(|step| step.why.is_some())
        .ok_or("no reason")?;
    assert_eq!(
        step.why.as_deref(),
        Some("nothing was changed: the file is read-only")
    );
    assert!(step.label.contains("\"path\":\"a.rs\""), "{}", step.label);
    Ok(())
}

#[test]
fn an_undone_task_says_so_and_a_changed_one_names_its_files() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let execution = started(&mut db, workspace, 1)?;
    let Gate::Run(operation) = ask(&mut db, &execution, "a.rs", true)? else {
        return Err("asked".into());
    };
    db.start_edit(&execution, operation)?;
    db.settle_edit(operation, Ok(()))?;
    db.cancel(execution.run)?;
    let run = db.run(execution.run)?;
    assert_eq!(
        (run.files.as_slice(), run.undone),
        (&["a.rs".to_owned()][..], 0)
    );
    assert!(db.start_undo(operation)?);
    db.settle_undo(operation, true)?;
    let run = db.run(execution.run)?;
    assert_eq!((run.files.len(), run.changed, run.undone), (0, 0, 1));
    Ok(())
}

#[test]
fn an_undo_is_told_to_the_agent_and_ends_what_was_remembered_and_watched() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let execution = started(&mut db, workspace, 1)?;
    let Gate::Run(operation) = ask(&mut db, &execution, "a.rs", true)? else {
        return Err("asked".into());
    };
    db.start_edit(&execution, operation)?;
    db.settle_edit(operation, Ok(()))?;
    let invocation = begin(&mut db, &execution)?.ok_or("revoked")?;
    db.complete(&execution, invocation, &answer("It is pink now.", vec![]))?;
    db.set_kept(execution.run, true)?;

    assert!(db.start_undo(operation)?);
    db.settle_undo(operation, false)?;
    assert!(db.run(execution.run)?.kept.is_some());
    assert!(db.start_undo(operation)?);
    db.settle_undo(operation, true)?;
    assert_eq!(db.run(execution.run)?.kept, None);
    assert_eq!(
        count(
            &db,
            "SELECT count(*) FROM memories WHERE kind = 'experience' AND status = 'current'"
        )?,
        0
    );

    let next = started(&mut db, workspace, 2)?;
    let told = db.transcript(&next, usize::MAX)?;
    let said: Vec<&str> = told
        .iter()
        .map(|entry| entry.message.content.as_str())
        .filter(|content| content.contains("It is pink now."))
        .collect();
    assert_eq!(said.len(), 1);
    assert!(said[0].starts_with("[undone:"), "{said:?}");
    let invocation = begin(&mut db, &next)?.ok_or("revoked")?;
    db.complete(&next, invocation, &answer("Hello.", vec![]))?;
    Ok(())
}
