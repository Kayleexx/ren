use super::*;
use protocol::{ApprovalKind, ApprovalView, Decision, DiffView, EditView, OperationId, Permission};

fn edit(risk: Option<&str>) -> EditView {
    EditView {
        path: "src/config.rs".into(),
        added: 1,
        removed: 1,
        creates: false,
        risk: risk.map(str::to_owned),
        undone: false,
    }
}

fn diff(lines: usize) -> Box<DiffView> {
    let more: String = (0..lines).map(|n| format!("+line {n}\n")).collect();
    Box::new(DiffView {
        edit: edit(None),
        first: 11,
        diff: format!(" fn timeout() -> u64 {{\n-    30\n+    60\n{more} }}\n"),
    })
}

fn operation() -> OperationId {
    OperationId::new(Uuid::from_u128(9))
}

fn asked(app: &mut App, risk: Option<&str>) -> Result<Vec<Effect>, Box<dyn std::error::Error>> {
    let run = task(1, "main", RunState::Waiting)?;
    let agents = app.agents.clone();
    let conversation = vec![MessageView {
        run: run.id,
        run_status: RunState::Waiting,
        role: Role::User,
        content: "raise the timeout".into(),
        report: None,
        tools: Vec::new(),
        failed: Vec::new(),
        unfinished: Vec::new(),
        incomplete: false,
    }];
    let approvals = vec![ApprovalView {
        exposed: false,
        edit: Some(edit(risk)),
        folder: None,
        target: None,
        operation: operation(),
        run: run.id,
        agent: AgentName::main(),
        tool: "edit_file".into(),
        arguments: "{}".into(),
        kind: ApprovalKind::Permission,
    }];
    Ok(app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        workspace: None,
        agent: AgentName::main(),
        agents,
        runs: vec![run],
        conversation: Some(conversation),
        activity: Some(protocol::ActivityView {
            reviews: Vec::new(),
            interrupted: Vec::new(),
            broken: Vec::new(),
            stopped: Vec::new(),
            proposals: 0,
            cursor: protocol::EventCursor(5),
            approvals,
            items: Vec::new(),
        }),
    })))))
}

fn decided(effects: &[Effect]) -> Option<Decision> {
    effects.iter().find_map(|effect| match effect {
        Effect::Send(Request::Decide { decision, .. }) => Some(*decision),
        _ => None,
    })
}

#[test]
fn a_change_can_be_allowed_only_once_it_is_on_screen() -> TestResult {
    let mut app = app()?;
    let effects = asked(&mut app, None)?;
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Diff(id) if *id == operation()))
    );
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("@main wants to edit src/config.rs   +1"));
    assert!(!shown.contains("Yes to all for this task"), "{shown}");
    press(&mut app, KeyCode::Right);
    assert_eq!(decided(&press(&mut app, KeyCode::Enter)), None);
    control(&mut app, 'a');
    for key in ['o', 'a'] {
        assert_eq!(decided(&press(&mut app, KeyCode::Char(key))), None);
    }
    press(&mut app, KeyCode::Esc);

    let mut long = diff(60);
    long.edit.added = 61;
    let run = app.runs[0].clone();
    if let Some(view) = &mut app.attention.activity {
        view.approvals[0].edit = Some(long.edit.clone());
    }
    app.update(Msg::Diff(operation(), Ok(long)));
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("line 59") && shown.contains("@main wants to edit src/config.rs"),
        "the question scrolled away: {shown}"
    );
    let _ = asked(&mut app, None)?;
    assert_eq!(app.runs[0].id, run.id);
    app.update(Msg::Diff(operation(), Ok(diff(0))));
    let shown = screen(&app, 80, 24)?;
    for text in ["11   fn timeout", "12 -     30", "12 +     60", "13   }"] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    assert!(shown.contains("Yes ") && shown.contains("Yes to all for this task"));
    assert_eq!(decided(&press(&mut app, KeyCode::Enter)), None);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert_eq!(
        decided(&press(&mut app, KeyCode::Enter)),
        Some(Decision::AllowTask)
    );
    Ok(())
}

#[test]
fn a_long_change_scrolls_above_its_buttons_and_auto_says_why_it_stopped() -> TestResult {
    let mut app = app()?;
    app.agents[0].edits = Permission::Allow;
    asked(&mut app, Some("it is a build file"))?;
    app.update(Msg::Diff(operation(), Ok(diff(60))));
    control(&mut app, 'a');
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("Auto stopped to ask: it is a build file"));
    assert!(shown.contains("Yes to all for this task") && shown.contains("more below"));
    assert!(!shown.contains("line 59"));
    for _ in 0..12 {
        press(&mut app, KeyCode::PageDown);
        screen(&app, 80, 24)?;
    }
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("line 59") && shown.contains("Yes to all for this task"));
    assert_eq!(decided(&alt(&mut app, 'd')), Some(Decision::Deny));
    Ok(())
}

#[test]
fn a_change_is_never_allowed_while_its_buttons_are_out_of_sight() -> TestResult {
    let mut app = app()?;
    asked(&mut app, None)?;
    app.update(Msg::Diff(operation(), Ok(diff(60))));
    screen(&app, 80, 24)?;
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::PageUp);
    assert!(!screen(&app, 80, 24)?.contains("Yes to all for this task"));
    press(&mut app, KeyCode::Right);
    assert!(screen(&app, 80, 24)?.contains("Yes to all for this task"));
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::PageUp);
    assert!(!screen(&app, 80, 24)?.contains("Yes to all for this task"));
    assert_eq!(decided(&press(&mut app, KeyCode::Enter)), None);
    assert!(screen(&app, 80, 24)?.contains("Yes to all for this task"));
    assert_eq!(
        decided(&press(&mut app, KeyCode::Enter)),
        Some(Decision::AllowOnce)
    );
    Ok(())
}

fn at_edit_row(app: &mut App) {
    press(app, KeyCode::Char('/'));
    type_text(app, "permissions");
    press(app, KeyCode::Enter);
    let rules = vec![protocol::PermissionView {
        tool: "edit_files".into(),
        permission: Permission::Ask,
    }];
    app.update(Msg::Permissions(AgentName::main(), Ok(rules)));
    press(app, KeyCode::Down);
}

#[test]
fn choosing_edits_without_asking_says_it_writes_without_review() -> TestResult {
    let mut app = app()?;
    at_edit_row(&mut app);
    assert!(!screen(&app, 80, 24)?.contains("without review"));
    let rules = vec![protocol::PermissionView {
        tool: "edit_files".into(),
        permission: Permission::Allow,
    }];
    app.update(Msg::Permissions(AgentName::main(), Ok(rules)));
    for width in [80, 110] {
        let shown = screen(&app, width, 24)?;
        assert!(shown.contains("without review"), "{shown}");
    }
    Ok(())
}

#[test]
fn bypass_takes_a_warning_and_a_choice_and_stays_labelled_until_it_ends() -> TestResult {
    let mut app = app()?;
    at_edit_row(&mut app);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains(" without asking [ask me] never "), "{shown}");
    assert!(alt(&mut app, 'b').is_empty());
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("Turn on BYPASS for @main?"), "{shown}");
    assert!(shown.contains("left/right, then enter"), "{shown}");
    assert!(shown.contains("without a review"), "{shown}");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    app.update(Msg::Paste("\n".into()));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert!(!app.bypassing(), "the first choice keeps asking");

    at_edit_row(&mut app);
    alt(&mut app, 'b');
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let effects = press(&mut app, KeyCode::Enter);
    let Some(Effect::Bypass(id, _)) = effects.iter().find(|e| matches!(e, Effect::Bypass(..)))
    else {
        return Err("no bypass was asked for".into());
    };
    for view in [View::Work, View::Memory, View::Runs, View::Team] {
        app.view = view;
        for (width, height) in [(110, 36), (80, 24), (50, 12), (30, 9)] {
            let shown = screen(&app, width, height)?;
            assert!(shown.contains("BYPASS ON"), "{view:?} {width}: {shown}");
        }
    }
    let shown = screen(&app, 110, 36)?;
    assert!(shown.contains("writes without review"), "{shown}");
    let ended = Msg::BypassEnded(crate::client::new_request_id(), Ok(()));
    app.update(ended);
    assert!(app.bypassing(), "an older one ending changes nothing");
    app.update(Msg::BypassEnded(*id, Ok(())));
    assert!(!app.bypassing() && !screen(&app, 80, 24)?.contains("BYPASS ON"));

    app.start_bypass();
    let effects = app.update(Msg::Click(crate::tui::app::Click::Key(KeyCode::Null)));
    assert!(app.bypassing() && effects.is_empty());
    app.selected = AgentName::try_from("sora".to_owned())?;
    let effects = app.update(Msg::Tick);
    assert!(effects.iter().any(|e| matches!(e, Effect::EndBypass)));
    assert!(!app.bypassing());
    Ok(())
}

#[test]
fn a_finished_task_offers_undo_and_says_what_was_left_alone() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.changed = 2;
    run.files = vec!["a.rs".into(), "b.rs".into()];
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Not checked: no test was run on it. Changed a.rs, b.rs")
            && shown.contains("Undo its changes")
    );
    press(&mut app, KeyCode::Right);
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(effects.as_slice(), [Effect::UndoPreview(id)] if *id == run.id),
        "undone unasked: {effects:?}"
    );
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("There is no redo"), "{shown}");
    assert!(shown.contains("Checking your files"), "{shown}");
    app.update(Msg::UndoSeen(
        run.id,
        Ok(protocol::UndoView {
            mixed: Vec::new(),
            undone: vec!["a.rs".into()],
            left: vec![protocol::LeftView {
                path: "b.rs".into(),
                why: "you changed it".into(),
            }],
        }),
    ));
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("GO BACK AS THEY WERE"), "{shown}");
    assert!(shown.contains("WILL BE LEFT ALONE"), "{shown}");
    assert!(shown.contains("b.rs: you changed it"), "{shown}");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("pick with"), "{shown}");
    press(&mut app, KeyCode::Left);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.overlay.is_none(), "saying no did not go back");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Undo(id)] if *id == run.id));
    app.update(Msg::Undone(Ok(protocol::UndoView {
        mixed: Vec::new(),
        undone: vec!["src/a.rs".into()],
        left: vec![protocol::LeftView {
            path: "src/b.rs".into(),
            why: "it was changed since".into(),
        }],
    })));
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("UNDONE") && shown.contains("src/a.rs"));
    assert!(shown.contains("src/b.rs: it was changed since"), "{shown}");
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());

    let mut page = report(run.clone());
    page.edits = vec![edit(None), edit(None)];
    page.edits[0].path = "src/made.rs".into();
    page.edits[0].creates = true;
    app.open(run.id, false);
    app.update(Msg::Opened(Ok(page)));
    assert!(screen(&app, 80, 24)?.contains("FILES IT CHANGED"));
    let effects = alt(&mut app, 'z');
    assert!(matches!(effects.as_slice(), [Effect::UndoPreview(_)]));
    let shown = screen(&app, 80, 24)?;
    assert!(
        shown.contains("WILL BE DELETED") && shown.contains("src/made.rs"),
        "{shown}"
    );
    assert!(alt(&mut app, 'z').is_empty());
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));
    alt(&mut app, 'z');
    press(&mut app, KeyCode::Left);
    press(&mut app, KeyCode::Right);
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Undo(_)]));
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));
    Ok(())
}

#[test]
fn bypass_set_in_another_window_is_labelled_here_too() -> TestResult {
    let mut app = app()?;
    assert!(!screen(&app, 80, 24)?.contains("BYPASS ON"));
    app.agents[0].bypassed = true;
    for view in [View::Work, View::Memory, View::Runs, View::Team] {
        app.view = view;
        for (width, height) in [(110, 36), (80, 24), (50, 12), (30, 9)] {
            let shown = screen(&app, width, height)?;
            assert!(shown.contains("BYPASS ON"), "{view:?} {width}: {shown}");
        }
    }
    assert!(screen(&app, 80, 24)?.contains("another window"));
    app.view = View::Work;
    at_edit_row(&mut app);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("BYPASS ON in another window"), "{shown}");
    alt(&mut app, 'b');
    assert!(!app.bypassing() && matches!(app.overlay, Some(Overlay::Permissions(_))));

    app.overlay = None;
    app.start_bypass();
    assert!(!screen(&app, 80, 24)?.contains("another window"));
    app.end_bypass();
    assert!(!screen(&app, 80, 24)?.contains("BYPASS ON"));
    app.agents[1].bypassed = true;
    assert!(
        !screen(&app, 80, 24)?.contains("BYPASS ON"),
        "that is @sora"
    );
    Ok(())
}

#[test]
fn an_answer_that_cannot_be_sent_leaves_the_question_open() -> TestResult {
    let mut app = app()?;
    asked(&mut app, None)?;
    app.update(Msg::Diff(operation(), Ok(diff(0))));
    screen(&app, 100, 30)?;
    app.offline = true;
    press(&mut app, KeyCode::Right);
    assert_eq!(decided(&press(&mut app, KeyCode::Enter)), None);
    assert!(screen(&app, 100, 30)?.contains("Yes to all for this task"));
    control(&mut app, 'a');
    for key in ['o', 'a', 'd'] {
        assert_eq!(decided(&press(&mut app, KeyCode::Char(key))), None);
    }
    assert!(screen(&app, 100, 30)?.contains("lost touch"));
    app.offline = false;
    assert_eq!(decided(&alt(&mut app, 'o')), Some(Decision::AllowOnce));
    Ok(())
}

#[test]
fn undo_offers_nothing_when_every_file_would_be_left_alone() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.changed = 1;
    run.files = vec!["a.rs".into()];
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::UndoSeen(
        run.id,
        Ok(protocol::UndoView {
            mixed: Vec::new(),
            undone: Vec::new(),
            left: vec![protocol::LeftView {
                path: "a.rs".into(),
                why: "you changed it".into(),
            }],
        }),
    ));
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("Nothing to undo"), "{shown}");
    assert!(!shown.contains("Undo them"), "{shown}");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.overlay.is_none());
    Ok(())
}

#[test]
fn undo_shows_the_lines_it_would_take_out_of_a_file_you_edited() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.changed = 1;
    run.files = vec!["a.rs".into()];
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::UndoSeen(
        run.id,
        Ok(protocol::UndoView {
            mixed: vec![protocol::MixedView {
                path: "a.rs".into(),
                diff: (0..60).map(|n| format!("-line {n}\n")).collect(),
            }],
            undone: Vec::new(),
            left: Vec::new(),
        }),
    ));
    let shown = screen(&app, 80, 30)?;
    for said in [
        "ONLY ITS OWN LINES GO",
        "-line 0",
        "more below",
        "Undo them",
    ] {
        assert!(shown.contains(said), "{said}: {shown}");
    }
    for _ in 0..12 {
        press(&mut app, KeyCode::PageDown);
        screen(&app, 80, 30)?;
    }
    let shown = screen(&app, 80, 30)?;
    assert!(shown.contains("-line 59"), "{shown}");
    assert!(shown.contains("Undo them"), "{shown}");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(!press(&mut app, KeyCode::Enter).is_empty());
    Ok(())
}

#[test]
fn a_move_or_delete_reads_like_the_other_finished_steps() {
    use super::super::tasks::{Told, told};
    let moved = r#"remove_file {"path":"a.md","to":"b.md"}"#;
    let gone = r#"remove_file {"path":"a.md","to":""}"#;
    assert_eq!(told(moved, Told::Done), "moved a.md to b.md");
    assert_eq!(told(gone, Told::Done), "deleted a.md");
    assert_eq!(told(gone, Told::Failed), "could not delete a.md");
}

#[test]
fn a_command_step_says_what_ran() {
    use super::super::tasks::{Told, told};
    let call = r#"run_command {"command":"cargo test"}"#;
    assert_eq!(told(call, Told::Done), "ran cargo test");
    assert_eq!(told(call, Told::Failed), "did not succeed: cargo test");
}

#[test]
fn a_discarded_task_says_so_and_not_that_it_answered() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.draft = Some(protocol::DraftState::Discarded);
    app.runs = vec![run];
    answered(&mut app, &["raised it"]);
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Discarded; your files are as they were") && !shown.contains("Answered"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_change_no_check_stands_behind_is_not_called_ready_or_broken() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Cancelled)?;
    run.draft = Some(protocol::DraftState::Open);
    run.files = vec!["a.rs".into()];
    run.changed = 1;
    app.runs = vec![run.clone()];
    answered(&mut app, &["raised it"]);
    app.review(run.id);
    app.update(Msg::Drafted(
        run.id,
        Ok(protocol::DraftView {
            continued: false,
            state: protocol::DraftState::Open,
            task: "raise it".into(),
            partial: false,
            files: Vec::new(),
            check: Some(Box::new(protocol::CheckView {
                command: String::new(),
                result: protocol::CheckResult::NotChecked,
                said: "the task did not finish, so look before you apply".into(),
                tests_changed: Vec::new(),
                untested: Vec::new(),
                cases: Vec::new(),
                old_only: false,
            })),
            output: None,
            receipt: Default::default(),
            ending: Some(protocol::Ending::Stuck),
            verdict: Some("Not finished: it stopped before it was done".into()),
            interrupted: None,
        }),
    ));
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Not finished") && !shown.contains("Not working yet"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn undo_from_the_task_page_lists_everything_the_draft_will_take_back() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.draft = Some(protocol::DraftState::Applied);
    run.changed = 2;
    app.runs = vec![run.clone()];
    let mut page = report(run.clone());
    page.edits = vec![edit(None)];
    page.edits[0].path = "src/later.rs".into();
    page.edits[0].creates = true;
    app.open(run.id, false);
    app.update(Msg::Opened(Ok(page)));
    alt(&mut app, 'z');
    app.update(Msg::UndoSeen(
        run.id,
        Ok(protocol::UndoView {
            mixed: Vec::new(),
            undone: vec!["src/first.rs".into(), "src/second.rs".into()],
            left: Vec::new(),
        }),
    ));
    let shown = screen(&app, 80, 30)?;
    assert!(
        shown.contains("src/first.rs")
            && shown.contains("src/second.rs")
            && !shown.contains("WILL BE DELETED"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_stopped_task_whose_changes_were_discarded_says_so() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Cancelled)?;
    run.draft = Some(protocol::DraftState::Discarded);
    app.runs = vec![run];
    answered(&mut app, &["raised it"]);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("changes discarded"), "{shown}");
    Ok(())
}

#[test]
fn nothing_is_said_to_be_working_once_ren_in_the_background_is_gone() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(0, "main", RunState::Running)?];
    answered(&mut app, &["partly written"]);
    app.conversation[0].run_status = RunState::Running;
    app.offline = true;
    let shown = screen(&app, 110, 30)?;
    assert!(shown.contains("lost touch"), "{shown}");
    for claim in ["working", "work goes on", "waiting for the model"] {
        assert!(!shown.contains(claim), "{claim}: {shown}");
    }
    Ok(())
}

#[test]
fn a_file_edited_several_times_is_listed_once() -> TestResult {
    let mut app = app()?;
    let run = task(0, "main", RunState::Completed)?;
    app.runs = vec![run.clone()];
    let mut page = report(run.clone());
    page.edits = vec![edit(None), edit(None), edit(None)];
    page.edits[2].path = "src/made.rs".into();
    app.open(run.id, false);
    app.update(Msg::Opened(Ok(page)));
    let shown = screen(&app, 80, 30)?;
    assert_eq!(shown.matches("src/config.rs").count(), 1, "{shown}");
    assert!(shown.contains("src/config.rs   2 changes"), "{shown}");
    assert!(shown.contains("src/made.rs   +1"), "{shown}");
    Ok(())
}

#[test]
fn a_reason_to_wait_that_is_over_is_not_shown_again() -> TestResult {
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Running)?;
    run.waiting = Some("running your tests before the first change".to_owned());
    app.runs = vec![run.clone()];
    answered(&mut app, &["partly written"]);
    app.conversation[0].run_status = RunState::Running;
    assert!(screen(&app, 110, 30)?.contains("before the first change"));
    app.update(Msg::Update(run.id, Update::Waiting { reason: None }));
    let shown = screen(&app, 110, 30)?;
    assert!(!shown.contains("before the first change"), "{shown}");
    Ok(())
}

#[test]
fn the_current_step_shows_how_long_it_has_taken() -> TestResult {
    let mut app = app()?;
    let run = task(0, "main", RunState::Running)?;
    app.runs = vec![run.clone()];
    answered(&mut app, &["partly written"]);
    app.conversation[0].run_status = RunState::Running;
    let step = |reason: &str| Update::Waiting {
        reason: Some(reason.to_owned()),
    };
    app.update(Msg::Update(run.id, step("running your tests")));
    app.pet.now += std::time::Duration::from_secs(45);
    let shown = screen(&app, 110, 30)?;
    assert!(shown.contains("running your tests 45s"), "{shown}");
    app.update(Msg::Update(run.id, step("waiting for the model")));
    let shown = screen(&app, 110, 30)?;
    assert!(shown.contains("waiting for the model 0s"), "{shown}");
    Ok(())
}

#[test]
fn a_continued_task_says_why_it_waits_when_writes_skip_review() -> TestResult {
    let why = "Waiting for you: part of this was done by a task that stopped.";
    let mut app = app()?;
    let mut run = task(0, "main", RunState::Completed)?;
    run.draft = Some(protocol::DraftState::Open);
    run.changed = 1;
    app.runs = vec![run.clone()];
    app.agents[0].edits = Permission::Allow;
    answered(&mut app, &["raised it"]);
    let mut view = protocol::DraftView {
        continued: true,
        state: protocol::DraftState::Open,
        task: "raise it".into(),
        partial: false,
        files: Vec::new(),
        check: None,
        output: None,
        receipt: Default::default(),
        ending: None,
        verdict: None,
        interrupted: None,
    };
    app.review(run.id);
    app.update(Msg::Drafted(run.id, Ok(view.clone())));
    assert!(screen(&app, 80, 30)?.contains(why));
    view.continued = false;
    app.update(Msg::Drafted(run.id, Ok(view)));
    assert!(!screen(&app, 80, 30)?.contains(why));
    Ok(())
}

#[test]
fn a_command_run_without_a_memory_limit_is_still_shown() {
    use super::super::tasks::{Told, told};
    let label = "run_command {\"command\":\"npm test\"} (no memory limit)";
    assert_eq!(told(label, Told::Done), "ran npm test (no memory limit)");
}
