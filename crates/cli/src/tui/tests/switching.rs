use super::*;

#[test]
fn the_lounge_shows_every_agent_and_opens_the_chosen_one() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Completed)?];
    app.home = true;
    let shown = screen(&app, 120, 36)?;
    for expected in ["good to see you again.", "sora", "read the answer", "talk"] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    for width in [1, 24, 60, 250] {
        screen(&app, width, 12)?;
    }
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "sora");
    assert!(!app.lounging() || app.conversation.is_empty());
    assert!(!app.home);
    Ok(())
}

#[test]
fn a_message_typed_on_home_is_never_taken_as_a_shortcut() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Completed)?];
    app.home = true;
    type_text(&mut app, "tell me");
    let shown = drawn(&app, &unicode(&app), 120, 36)?;
    assert!(
        !shown.contains("enter open")
            && !shown.contains("answer ↩")
            && shown.contains("enter send ·"),
        "{shown}"
    );
    assert_eq!(app.composer.to_string(), "tell me");
    assert_eq!(app.view, View::Work);
    assert!(app.overlay.is_none());

    app.composer.clear();
    press(&mut app, KeyCode::Up);
    assert_eq!(app.view, View::Team);
    Ok(())
}

#[test]
fn the_journal_stays_visible_beside_the_creatures_at_every_height() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Completed)?];
    app.home = true;
    let theme = unicode(&app);
    for crowd in [0, 5] {
        for n in 0..crowd {
            app.agents.push(agent(&format!("agent{n}"))?);
        }
        for height in 24..50 {
            let shown = drawn(&app, &theme, 90, height)?;
            assert!(shown.contains("today"), "{height}\n{shown}");
            assert!(height < 30 || shown.contains('▀'), "{height}\n{shown}");
        }
    }
    Ok(())
}

#[test]
fn another_agent_finishing_is_announced_without_switching() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Running)?];
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        workspace: None,
        activity: None,
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![task(1, "sora", RunState::Completed)?],
        conversation: Some(Vec::new()),
    }))));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|n| n.starts_with("@sora finished"))
    );
    assert_eq!(app.selected.as_str(), "main");
    Ok(())
}

#[test]
fn a_name_on_its_own_switches_to_that_agent_without_sending() -> TestResult {
    for typed in ["@so", "@sora ", "@SORA "] {
        let mut app = app()?;
        type_text(&mut app, typed);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::Submit { .. })),
            "{typed}"
        );
        assert_eq!(app.selected.as_str(), "sora", "{typed}");
        assert!(app.composer.is_empty(), "{typed}");
        type_text(&mut app, "@main");
        press(&mut app, KeyCode::Enter);
        assert!(app.selected.is_main(), "{typed}");
    }
    Ok(())
}

#[test]
fn switching_to_an_agent_with_nothing_said_stays_in_its_conversation() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    app.home = true;
    assert!(app.lounging());
    type_text(&mut app, "@sora");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "sora");
    assert!(!app.lounging(), "{}", screen(&app, 100, 30)?);
    Ok(())
}

#[test]
fn naming_the_agent_you_are_with_never_attaches_a_file_of_that_name() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "@main");
    file_found(&mut app, "main", "src/main.rs");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(submitted(&effects).is_none());
    assert!(app.composer.is_empty(), "{:?}", &*app.composer);
    assert!(app.selected.is_main());
    Ok(())
}

#[test]
fn a_file_with_an_agents_name_is_still_offered_after_the_agent() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "@sora");
    file_found(&mut app, "sora", "./sora");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer, "@./sora ");
    assert!(app.selected.is_main());
    Ok(())
}

#[test]
fn a_leading_name_switches_and_sends_the_rest_there() -> TestResult {
    for typed in ["@sora fix the readme", "  @SORA: fix the readme"] {
        let mut app = app()?;
        type_text(&mut app, typed);
        assert!(screen(&app, 100, 30)?.contains("send to @sora"), "{typed}");
        let effects = press(&mut app, KeyCode::Enter);
        assert_eq!(
            sent(submitted(&effects)),
            Some(("sora", None, "fix the readme")),
            "{typed}"
        );
        assert_eq!(app.selected.as_str(), "sora");
        app.update(Msg::Submitted(Ok(RunId::new(Uuid::nil()))));
        type_text(&mut app, "@main");
        press(&mut app, KeyCode::Enter);
        assert!(app.composer.is_empty(), "the sent text came back");
    }
    Ok(())
}

#[test]
fn switching_and_sending_keeps_the_other_draft_and_a_failure_keeps_the_text() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "@sora");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "half written");
    control(&mut app, 'k');
    type_text(&mut app, "switch main");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "@sora go");
    let first = press(&mut app, KeyCode::Enter);
    let [.., Effect::Submit { id, .. }] = first.as_slice() else {
        return Err("no submission".into());
    };
    let id = *id;
    assert_eq!(app.composer, "half written");
    app.update(Msg::Submitted(Err(ClientError::Timeout)));
    assert_eq!(app.composer, "half written");
    app.offline = false;
    app.composer.clear();
    type_text(&mut app, "@main");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer, "@sora go");
    let retry = press(&mut app, KeyCode::Enter);
    assert!(
        retry
            .iter()
            .any(|e| matches!(e, Effect::Submit { id: again, .. } if *again == id))
    );
    Ok(())
}

#[test]
fn ask_with_a_task_delegates_in_one_step_and_stays_here() -> TestResult {
    for typed in ["/ask @sora read Cargo.toml", "/ask sora read Cargo.toml"] {
        let mut app = app()?;
        type_text(&mut app, typed);
        let effects = press(&mut app, KeyCode::Enter);
        assert_eq!(
            sent(submitted(&effects)),
            Some(("main", Some("sora"), "read Cargo.toml")),
            "{typed}: {:?}",
            &*app.composer
        );
        assert!(app.selected.is_main());
    }
    Ok(())
}

#[test]
fn an_unknown_name_is_pointed_out_and_nothing_is_sent() -> TestResult {
    for typed in ["@mian", "@mian fix it", "@@main", "/ask @mian do it"] {
        let mut app = app()?;
        type_text(&mut app, typed);
        press(&mut app, KeyCode::Esc);
        let effects = press(&mut app, KeyCode::Enter);
        assert!(submitted(&effects).is_none(), "{typed}");
        assert_eq!(app.composer, typed);
        assert!(screen(&app, 100, 30)?.contains("no agent"), "{typed}");
    }
    Ok(())
}

#[test]
fn files_and_later_names_stay_part_of_a_message() -> TestResult {
    for typed in [
        "@Cargo.toml explain",
        "@./sora explain",
        "what about @sora's findings?",
    ] {
        let mut app = app()?;
        type_text(&mut app, typed);
        press(&mut app, KeyCode::Esc);
        let effects = press(&mut app, KeyCode::Enter);
        assert_eq!(
            sent(submitted(&effects)),
            Some(("main", None, typed)),
            "{typed}"
        );
    }
    Ok(())
}

#[test]
fn a_restart_restores_the_agent_its_drafts_and_a_pending_ask() -> TestResult {
    let mut before = app()?;
    type_text(&mut before, "for main");
    control(&mut before, 'k');
    type_text(&mut before, "switch sora");
    press(&mut before, KeyCode::Enter);
    press(&mut before, KeyCode::Enter);
    type_text(&mut before, "/ask @main");
    press(&mut before, KeyCode::Esc);
    press(&mut before, KeyCode::Enter);
    type_text(&mut before, "check this");
    let mut after = app()?;
    after.restore(before.place());
    assert_eq!(after.selected.as_str(), "sora");
    let effects = press(&mut after, KeyCode::Enter);
    assert_eq!(
        sent(submitted(&effects)),
        Some(("sora", Some("main"), "check this"))
    );
    after.update(Msg::Submitted(Ok(RunId::new(Uuid::nil()))));
    type_text(&mut after, "@main");
    press(&mut after, KeyCode::Enter);
    assert_eq!(after.composer, "for main");
    Ok(())
}

#[test]
fn an_unsent_draft_is_shown_on_reopening_and_typing_adds_to_it() -> TestResult {
    let mut left = app()?;
    type_text(&mut left, "after the kill");
    let mut reopened = app()?;
    reopened.restore(left.place());
    reopened.home = true;
    assert!(screen(&reopened, 100, 30)?.contains("after the kill"));
    type_text(&mut reopened, " right 1");
    let effects = press(&mut reopened, KeyCode::Enter);
    assert_eq!(
        sent(submitted(&effects)),
        Some(("main", None, "after the kill right 1"))
    );
    Ok(())
}

#[test]
fn a_snapshot_for_the_agent_left_behind_changes_nothing() -> TestResult {
    let mut app = app()?;
    app.update(Msg::Tick);
    type_text(&mut app, "@sora");
    press(&mut app, KeyCode::Enter);
    let late = Snapshot {
        workspace: None,
        agent: AgentName::main(),
        agents: vec![],
        runs: vec![],
        conversation: Some(vec![MessageView {
            report: None,
            run: RunId::new(Uuid::nil()),
            run_status: RunState::Completed,
            role: Role::Assistant,
            content: "main's answer".into(),
            tools: vec![],
            failed: Vec::new(),
            unfinished: Vec::new(),
            incomplete: false,
        }]),
        activity: None,
    };
    let effects = app.update(Msg::Snapshot(Ok(Box::new(late))));
    assert_eq!(app.selected.as_str(), "sora");
    assert!(app.conversation.is_empty() && app.agents.len() == 2);
    assert!(effects.iter().any(|e| matches!(e, Effect::Refresh)));
    Ok(())
}

#[test]
fn names_sharing_a_prefix_and_a_new_agent_switch_exactly() -> TestResult {
    let mut app = app()?;
    app.update(Msg::Created(Ok(agent("so")?)));
    assert_eq!(app.selected.as_str(), "so");
    type_text(&mut app, "@sora");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "sora");
    type_text(&mut app, "@so");
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "so");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert_eq!(app.selected.as_str(), "so");
    Ok(())
}

#[test]
fn opening_ren_on_a_named_agent_wins_over_where_it_was_left() -> TestResult {
    let sora = AgentName::try_from("sora".to_owned())?;
    let mut left = app()?;
    type_text(&mut left, "for main");
    let mut named = App::new(Start::Work(Some(sora.clone())), "/work".into());
    named.restore(left.place());
    assert_eq!(named.selected, sora);
    assert!(named.composer.is_empty());
    let mut plain = App::new(Start::Work(None), "/work".into());
    plain.restore(left.place());
    assert!(plain.selected.is_main());
    assert_eq!(plain.composer, "for main");
    Ok(())
}

#[test]
fn a_model_changed_elsewhere_is_shown_on_the_open_screen() -> TestResult {
    let mut app = app()?;
    let mut workspace = app.workspace.clone().ok_or("no workspace")?;
    workspace.model = ModelSettings::Mock {
        script: "/elsewhere".into(),
    };
    let snapshot = Snapshot {
        workspace: Some(workspace.clone()),
        agent: app.selected.clone(),
        agents: app.agents.clone(),
        runs: Vec::new(),
        conversation: Some(Vec::new()),
        activity: None,
    };
    app.update(Msg::Snapshot(Ok(Box::new(snapshot))));
    assert_eq!(app.workspace, Some(workspace));
    Ok(())
}

#[test]
fn home_never_says_enter_opens_an_answer_while_a_draft_would_be_sent() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "main", RunState::Completed)?];
    app.home = true;
    type_text(&mut app, "half a message");
    let shown = screen(&app, 120, 36)?;
    assert!(!shown.contains("enter  read the answer"), "{shown}");
    Ok(())
}
