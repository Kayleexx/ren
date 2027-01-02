use super::*;

#[test]
fn shutdown_needs_an_explicit_confirmation() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "shutdown");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 80, 24)?.contains("Stop Ren completely?"));
    assert!(app.update(Msg::Paste("\n".into())).is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none() && !app.quit);

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "shutdown");
    press(&mut app, KeyCode::Enter);
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Shutdown]));
    app.update(Msg::Stopped(Ok(())));
    assert!(app.quit);
    Ok(())
}

#[test]
fn questions_news_and_delegated_work_come_from_records_and_need_a_deliberate_answer() -> TestResult
{
    let mut app = app()?;
    let run = |n: u128, agent: &str, parent: Option<u128>, status| -> Result<_, &'static str> {
        Ok(protocol::RunView {
            id: RunId::new(Uuid::from_u128(n)),
            agent: AgentName::try_from(agent.to_owned())?,
            input: format!("job {n}"),
            status,
            result: None,
            error: None,
            created_at: protocol::Timestamp(0),
            parent: parent.map(|p| RunId::new(Uuid::from_u128(p))),
            waiting: (status == RunState::Waiting).then(|| "waiting on other agents".to_owned()),
            changed: 0,
            files: Vec::new(),
            undone: 0,
            ran: Vec::new(),
            web: Vec::new(),
            draft: None,
            repaired: false,
            unmet: false,
            left_out: Vec::new(),
            unshown: false,
            missing: Vec::new(),
            cut: false,
            check: None,
            outdated: false,
            kept: None,
        })
    };
    let parent = run(1, "main", None, RunState::Waiting)?;
    let operation = protocol::OperationId::new(Uuid::from_u128(9));
    app.notice = Some("reconnected".into());
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        workspace: None,
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![parent.clone(), run(2, "sora", Some(1), RunState::Running)?],
        conversation: Some(vec![MessageView {
            run: parent.id,
            run_status: RunState::Waiting,
            role: Role::User,
            content: "big job".into(),
            report: None,
            tools: Vec::new(),
            failed: Vec::new(),
            unfinished: Vec::new(),
            incomplete: false,
        }]),
        activity: Some(protocol::ActivityView {
            reviews: Vec::new(),
            interrupted: Vec::new(),
            broken: Vec::new(),
            stopped: Vec::new(),
            proposals: 0,
            cursor: protocol::EventCursor(5),
            approvals: vec![protocol::ApprovalView {
                exposed: false,
                edit: None,
                folder: None,
                target: None,
                operation,
                run: parent.id,
                agent: AgentName::main(),
                tool: "delegate".into(),
                arguments: "{\"agent\":\"sora\"}".into(),
                kind: protocol::ApprovalKind::Permission,
            }],
            items: vec![protocol::ActivityItem {
                kind: protocol::ActivityKind::Completed,
                run: run(3, "sora", None, RunState::Completed)?,
            }],
        }),
    }))));
    assert!(app.notice.is_none(), "a new question is not hidden");
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("@main needs your answer"), "{shown}");
    assert!(shown.contains("waiting on other agents"), "{shown}");
    assert!(
        shown.contains("@sora job 2") && shown.contains("working"),
        "{shown}"
    );
    let asked = crate::tui::attention::needed(&app);
    assert_eq!(
        asked[0].0,
        "@main needs your answer to ask other agents: job 1"
    );

    control(&mut app, 'a');
    assert!(screen(&app, 100, 30)?.contains("agent: sora"));
    // Neither Enter nor a paste approves anything.
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.update(Msg::Paste("a".into())).is_empty());
    // Nor does a shortcut: pressing ctrl+a again must not mean "always allow".
    for shortcut in ['a', 'o', 'y', 'n'] {
        assert!(
            control(&mut app, shortcut).is_empty(),
            "ctrl+{shortcut} answered"
        );
    }
    assert!(matches!(app.overlay, Some(Overlay::Question(..))));
    // And ctrl+d detaches without answering, as the footer says.
    assert!(control(&mut app, 'd').is_empty() && app.quit);
    app.quit = false;
    control(&mut app, 'a');
    if let Some(activity) = &mut app.attention.activity {
        for approval in &mut activity.approvals {
            approval.exposed = true;
        }
    }
    let exposed = screen(&app, 100, 30)?;
    assert!(exposed.contains("has seen web"), "{exposed}");
    assert!(!exposed.contains("Always yes"), "{exposed}");
    assert!(alt(&mut app, 'a').is_empty(), "there is no standing yes");
    for approval in app
        .attention
        .activity
        .iter_mut()
        .flat_map(|a| &mut a.approvals)
    {
        approval.exposed = false;
        approval.tool = "install_packages".to_owned();
    }
    let download = screen(&app, 100, 30)?;
    assert!(!download.contains("Always yes"), "{download}");
    assert!(
        alt(&mut app, 'a').is_empty(),
        "a download has no standing yes"
    );
    let effects = alt(&mut app, 'o');
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Decide { operation: id, decision: protocol::Decision::AllowOnce })]
            if *id == operation
    ));
    assert!(app.overlay.is_none() && app.attention.approvals().is_empty());
    assert!(screen(&app, 100, 30)?.contains("1 update while you were away"));

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "activity");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.view, crate::tui::app::View::Runs));

    let data = tempfile::tempdir()?;
    let workspace = WorkspaceId::new(Uuid::nil());
    app.attention.save(data.path(), workspace)?;
    app.attention.since = None;
    app.attention.load(data.path(), workspace);
    assert_eq!(app.attention.since(), protocol::EventCursor(5));
    // Small terminals must still draw every new page.
    app.question(None);
    screen(&app, 30, 9)?;
    Ok(())
}

#[test]
fn permissions_change_only_by_a_deliberate_arrow_and_show_what_the_daemon_says() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "permissions");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Permissions { change: None, .. }]
    ));
    let rules = vec![protocol::PermissionView {
        tool: "delegate".into(),
        permission: protocol::Permission::Ask,
    }];
    app.update(Msg::Permissions(AgentName::main(), Ok(rules)));
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("Ask other agents") && shown.contains("[ask me]"),
        "{shown}"
    );
    assert!(
        shown.contains("No ends a running task") && !shown.contains("cannot run"),
        "{shown}"
    );
    assert!(!shown.contains("use the web"), "{shown}");

    press(&mut app, KeyCode::Down);
    for code in [KeyCode::Enter, KeyCode::Char(' '), KeyCode::Char('a')] {
        assert!(press(&mut app, code).is_empty(), "{code:?} changed a rule");
    }
    assert!(app.update(Msg::Paste("a\n".into())).is_empty());
    let effects = press(&mut app, KeyCode::Right);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Permissions { change: Some((tool, protocol::Permission::Deny)), .. }]
            if tool == "delegate"
    ));
    // Nothing is shown as changed until the daemon answers.
    assert!(screen(&app, 100, 30)?.contains("[ask me]"));

    // The first row picks the agent.
    press(&mut app, KeyCode::Up);
    let effects = press(&mut app, KeyCode::Right);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Permissions { agent, change: None }] if agent.as_str() == "sora"
    ));
    screen(&app, 30, 9)?;
    // Every rule stays on a short screen, with the warning about denying.
    let all = [
        "list_files",
        "read_file",
        "search_files",
        "calculate",
        "sha256",
        "delegate",
    ]
    .map(|tool| protocol::PermissionView {
        tool: tool.into(),
        permission: protocol::Permission::Allow,
    });
    let sora = AgentName::try_from("sora".to_owned())?;
    app.update(Msg::Permissions(sora, Ok(all.into())));
    let small = screen(&app, 50, 18)?;
    assert!(small.contains("Ask other agents"), "{small}");
    assert!(small.contains("deny ends tasks"), "{small}");
    Ok(())
}

#[test]
fn enter_alone_never_answers_a_permission_question() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(1));
    app.conversation = vec![said(run, None)];
    app.attention.apply(Some(protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        stopped: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor::START,
        items: Vec::new(),
        approvals: vec![protocol::ApprovalView {
            exposed: false,
            edit: None,
            folder: None,
            target: None,
            operation: protocol::OperationId::new(Uuid::from_u128(2)),
            run,
            agent: AgentName::main(),
            tool: "delegate".into(),
            arguments: r#"{"agent":"sora"}"#.into(),
            kind: protocol::ApprovalKind::Permission,
        }],
    }));
    assert!(screen(&app, 100, 30)?.contains("Always yes"));
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    type_text(&mut app, "hi");
    press(&mut app, KeyCode::Right);
    assert!(
        !press(&mut app, KeyCode::Enter)
            .iter()
            .any(|e| matches!(e, Effect::Send(Request::Decide { .. })))
    );
    app.composer.clear();
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Send(Request::Decide {
            decision: protocol::Decision::Deny,
            ..
        })]
    ));
    Ok(())
}

#[test]
fn switching_while_work_runs_or_a_question_waits_cancels_and_grants_nothing() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Running)?];
    app.update(Msg::Update(
        RunId::new(Uuid::from_u128(1)),
        Update::Draft {
            text: "half an answer".into(),
        },
    ));
    asked(&mut app)?;
    for name in ["@sora", "@main", "@sora"] {
        type_text(&mut app, name);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(
            effects
                .iter()
                .all(|e| !matches!(e, Effect::Send(_) | Effect::Submit { .. })),
            "{name}: {effects:?}"
        );
    }
    assert_eq!(app.selected.as_str(), "sora");
    assert!(!screen(&app, 100, 30)?.contains("half an answer"));
    assert_eq!(app.attention.approvals().len(), 1);
    Ok(())
}

#[test]
fn an_answer_only_ever_applies_to_the_request_on_screen() -> TestResult {
    let mut app = app()?;
    asked(&mut app)?;
    control(&mut app, 'a');
    let replaced = protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        stopped: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor(6),
        approvals: vec![protocol::ApprovalView {
            exposed: false,
            edit: None,
            folder: None,
            target: None,
            operation: protocol::OperationId::new(Uuid::from_u128(10)),
            run: RunId::new(Uuid::from_u128(2)),
            agent: AgentName::main(),
            tool: "delegate".into(),
            arguments: "{\"agent\":\"sora\"}".into(),
            kind: protocol::ApprovalKind::Permission,
        }],
        items: vec![],
    };
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        workspace: None,
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![],
        conversation: Some(vec![]),
        activity: Some(replaced),
    }))));
    assert!(app.overlay.is_none());
    let effects = alt(&mut app, 'o');
    assert!(!effects.iter().any(|e| matches!(e, Effect::Send(_))));
    Ok(())
}

#[test]
fn quiet_hides_finished_work_but_never_what_needs_the_user() -> TestResult {
    let mut app = app()?;
    let stopped = protocol::StoppedView {
        run: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        goal: "ship it".into(),
        stop: protocol::ObjectiveStop::Budget,
        episode: 1,
    };
    let done = protocol::ActivityItem {
        kind: protocol::ActivityKind::Completed,
        run: protocol::RunView {
            id: RunId::new(Uuid::from_u128(2)),
            agent: AgentName::main(),
            input: "tidy".into(),
            status: RunState::Completed,
            result: None,
            error: None,
            created_at: protocol::Timestamp(0),
            parent: None,
            waiting: None,
            changed: 0,
            files: Vec::new(),
            undone: 0,
            ran: Vec::new(),
            web: Vec::new(),
            draft: None,
            repaired: false,
            unmet: false,
            left_out: Vec::new(),
            unshown: false,
            missing: Vec::new(),
            cut: false,
            check: None,
            outdated: false,
            kept: None,
        },
    };
    let view = |stopped| protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        cursor: protocol::EventCursor(1),
        approvals: Vec::new(),
        stopped,
        items: vec![done.clone()],
        proposals: 0,
    };
    app.attention.apply(Some(view(Vec::new())));
    assert!(
        app.attention
            .headline("·", false)
            .is_some_and(|h| h.contains("1 update"))
    );
    assert_eq!(app.attention.headline("·", true), None);
    app.attention.apply(Some(view(vec![stopped])));
    app.prefs.quiet = true;
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("@main's goal stopped"), "{shown}");
    app.act("activity", "/activity");
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("NEEDS YOU") && shown.contains("ship"),
        "{shown}"
    );
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        effects.iter().all(|e| matches!(e, Effect::Open(_))) && !effects.is_empty(),
        "{effects:?}"
    );
    assert_eq!(app.attention.needs(), 1);

    let held = app.attention.stopped()[0].clone();
    app.attention
        .postpone(crate::tui::attention::Needed::Decide(held.run));
    assert_eq!(app.attention.needs(), 0);
    let again = protocol::StoppedView { episode: 2, ..held };
    app.attention.apply(Some(view(vec![again])));
    assert_eq!(app.attention.needs(), 1, "stopping again is a new question");
    Ok(())
}

#[test]
fn something_put_off_stays_listed_survives_a_restart_and_is_never_answered() -> TestResult {
    let data = tempfile::tempdir()?;
    let workspace = protocol::WorkspaceId::new(Uuid::from_u128(9));
    let question = protocol::ApprovalView {
        exposed: false,
        edit: None,
        folder: None,
        target: None,
        operation: protocol::OperationId::new(Uuid::from_u128(3)),
        run: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        tool: "read_file".into(),
        arguments: "{}".into(),
        kind: protocol::ApprovalKind::Permission,
    };
    let done = |n: u128| protocol::ActivityItem {
        kind: protocol::ActivityKind::Completed,
        run: protocol::RunView {
            id: RunId::new(Uuid::from_u128(10 + n)),
            agent: AgentName::main(),
            input: format!("tidy {n}"),
            status: RunState::Completed,
            result: None,
            error: None,
            created_at: protocol::Timestamp(0),
            parent: None,
            waiting: None,
            changed: 0,
            files: Vec::new(),
            undone: 0,
            ran: Vec::new(),
            web: Vec::new(),
            draft: None,
            repaired: false,
            unmet: false,
            left_out: Vec::new(),
            unshown: false,
            missing: Vec::new(),
            cut: false,
            check: None,
            outdated: false,
            kept: None,
        },
    };
    let view = |approvals| protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        cursor: protocol::EventCursor(1),
        approvals,
        stopped: Vec::new(),
        items: vec![done(1), done(2), done(3)],
        proposals: 0,
    };
    let mut app = app()?;
    app.attention.load(data.path(), workspace);
    app.attention.apply(Some(view(vec![question.clone()])));
    app.act("activity", "/activity");
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("NEEDS YOU"), "{shown}");
    let effects = alt(&mut app, 'l');
    assert!(
        effects.iter().all(|e| matches!(e, Effect::Open(_))),
        "{effects:?}"
    );
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("LATER") && !shown.contains("NEEDS YOU"),
        "{shown}"
    );
    assert_eq!(app.attention.needs(), 0);
    let mut reopened = self::app()?;
    reopened.attention.load(data.path(), workspace);
    reopened.attention.apply(Some(view(vec![question.clone()])));
    assert_eq!(reopened.attention.needs(), 0);
    reopened.act("activity", "/activity");
    let effects = alt(&mut reopened, 'l');
    assert!(
        effects.iter().all(|e| matches!(e, Effect::Open(_))),
        "{effects:?}"
    );
    assert_eq!(reopened.attention.needs(), 1);
    alt(&mut reopened, 'l');
    reopened.attention.apply(Some(view(Vec::new())));
    reopened.attention.apply(Some(view(vec![question])));
    assert_eq!(
        reopened.attention.needs(),
        1,
        "a question that left is not still put off"
    );
    Ok(())
}

#[test]
fn a_goal_stopped_for_you_is_not_cancelled_by_clearing_a_draft_or_shown_as_working() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(1));
    app.runs = vec![protocol::RunView {
        id: run,
        agent: AgentName::main(),
        input: "big goal".into(),
        status: RunState::Waiting,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
        changed: 0,
        files: Vec::new(),
        undone: 0,
        ran: Vec::new(),
        web: Vec::new(),
        draft: None,
        repaired: false,
        unmet: false,
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        outdated: false,
        kept: None,
    }];
    app.conversation = vec![said(run, None)];
    app.attention.apply(Some(protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor::START,
        items: Vec::new(),
        approvals: Vec::new(),
        stopped: vec![protocol::StoppedView {
            run,
            agent: AgentName::main(),
            goal: "big goal".into(),
            stop: protocol::ObjectiveStop::Budget,
            episode: 1,
        }],
    }));
    assert!(!screen(&app, 100, 30)?.contains("ctrl+c stop"));
    type_text(&mut app, "half a thought");
    assert!(control(&mut app, 'c').is_empty());
    assert!(app.composer.is_empty());
    assert!(control(&mut app, 'c').is_empty());
    assert!(screen(&app, 100, 30)?.contains("nothing is running"));
    press(&mut app, KeyCode::Right);
    assert!(screen(&app, 100, 30)?.contains("goal stopped"));

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "cancel");
    let cancels = |effects: &[Effect], wanted: RunId| matches!(effects, [Effect::Send(Request::Cancel { run })] if *run == wanted);
    assert!(cancels(&press(&mut app, KeyCode::Enter), run));

    let older = RunId::new(Uuid::from_u128(5));
    let mut running = app.runs[0].clone();
    (running.id, running.status) = (older, RunState::Running);
    app.runs.push(running);
    assert!(cancels(&control(&mut app, 'c'), older));

    let quick = RunId::new(Uuid::from_u128(6));
    let mut now = app.runs[1].clone();
    (now.id, now.status) = (quick, RunState::Running);
    app.runs[1].status = RunState::Queued;
    app.runs.insert(0, now);
    assert!(
        cancels(&control(&mut app, 'c'), quick),
        "the paused task stays"
    );
    Ok(())
}

#[test]
fn a_denied_folder_can_be_set_back_to_asking() -> TestResult {
    let mut app = app()?;
    app.overlay = Some(Overlay::Permissions(
        crate::tui::permissions::Permissions::new(AgentName::main()),
    ));
    if let Some(Overlay::Permissions(page)) = &mut app.overlay {
        page.rules = Some(vec![protocol::PermissionView {
            tool: "folder:/tmp/notes".to_owned(),
            permission: protocol::Permission::Deny,
        }]);
    }
    assert!(alt(&mut app, 'a').is_empty(), "not on the agent row");
    press(&mut app, KeyCode::Down);
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("Press a to be asked again"), "{shown}");
    let sent = alt(&mut app, 'a');
    assert!(matches!(
        sent.as_slice(),
        [Effect::Permissions { change: Some((tool, protocol::Permission::Ask)), .. }]
            if tool == "folder:/tmp/notes"
    ));
    Ok(())
}

#[test]
fn a_file_outside_the_project_is_never_called_inside_it() -> TestResult {
    let mut app = app()?;
    app.attention.apply(Some(protocol::ActivityView {
        reviews: Vec::new(),
        interrupted: Vec::new(),
        broken: Vec::new(),
        stopped: Vec::new(),
        proposals: 0,
        cursor: protocol::EventCursor::START,
        items: Vec::new(),
        approvals: vec![protocol::ApprovalView {
            exposed: false,
            edit: None,
            folder: Some("/srv/clients".into()),
            target: Some("/srv/clients/notes.txt".into()),
            operation: protocol::OperationId::new(Uuid::from_u128(2)),
            run: RunId::new(Uuid::from_u128(1)),
            agent: AgentName::main(),
            tool: "read_file".into(),
            arguments: r#"{"path":"/srv/clients/notes.txt"}"#.into(),
            kind: protocol::ApprovalKind::Permission,
        }],
    }));
    control(&mut app, 'a');
    let shown = screen(&app, 100, 30)?;
    assert!(!shown.contains("inside this project"), "{shown}");
    assert!(shown.contains("outside this project"), "{shown}");
    assert!(shown.contains("everything in /srv/clients"), "{shown}");
    Ok(())
}
