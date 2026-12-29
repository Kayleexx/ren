use super::*;
use protocol::{ErrorBody, ErrorKind, ProtocolError};

#[test]
fn a_task_stays_in_the_composer_until_saved_and_retries_with_the_same_id() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "hello");
    let first = press(&mut app, KeyCode::Enter);
    let [Effect::Submit { id, .. }] = first.as_slice() else {
        return Err("no submission".into());
    };
    assert!(press(&mut app, KeyCode::Enter).is_empty(), "no double send");

    app.update(Msg::Submitted(Err(ClientError::Timeout)));
    assert_eq!(app.composer, "hello");
    assert!(app.offline);
    let retry = press(&mut app, KeyCode::Enter);
    assert!(matches!(retry.as_slice(), [Effect::Submit { id: again, .. }] if again == id));

    app.update(Msg::Submitted(Ok(RunId::new(Uuid::nil()))));
    assert!(app.composer.is_empty());
    Ok(())
}

#[test]
fn a_stopping_or_vanished_daemon_is_watched_for_until_it_is_back() -> TestResult {
    for lost in [
        ClientError::Refused(ErrorBody {
            kind: ErrorKind::ShuttingDown,
            message: "the daemon is stopping".to_owned(),
        }),
        ClientError::Protocol(ProtocolError::Incomplete),
    ] {
        let mut app = app()?;
        app.update(Msg::Changed(Err(lost)));
        assert!(app.offline && app.notice.is_none());
        let retry = app.update(Msg::Tick);
        assert!(matches!(retry.as_slice(), [Effect::Refresh]));
        let back = app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
            workspace: None,
            activity: None,
            agent: AgentName::main(),
            agents: app.agents.clone(),
            runs: Vec::new(),
            conversation: Some(Vec::new()),
        }))));
        assert!(!app.offline);
        assert!(back.iter().any(|e| matches!(e, Effect::Watch(_))));
    }
    Ok(())
}

#[test]
fn paste_never_runs_commands_and_literal_prefixes_are_sent() -> TestResult {
    let mut app = app()?;
    assert!(app.update(Msg::Paste("/detach\r\n@sora".into())).is_empty());
    assert!(!app.quit && app.overlay.is_none());
    assert_eq!(app.composer, "/detach\n@sora");

    app.composer = "\\@sora hi".into();
    let effects = press(&mut app, KeyCode::Enter);
    let [
        Effect::Submit {
            request: Request::Submit { text, agent, .. },
            ..
        },
    ] = effects.as_slice()
    else {
        return Err("no submission".into());
    };
    assert_eq!((text.as_str(), agent.as_str()), ("@sora hi", "main"));
    Ok(())
}

#[test]
fn switching_agents_keeps_each_draft_and_cancels_nothing() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "for main");
    control(&mut app, 'k');
    type_text(&mut app, "switch sr");
    press(&mut app, KeyCode::Enter);
    let effects = press(&mut app, KeyCode::Enter);
    assert_eq!(app.selected.as_str(), "sora");
    assert!(app.composer.is_empty());
    assert!(!effects.iter().any(|e| matches!(e, Effect::Send(_))));
    control(&mut app, 'k');
    type_text(&mut app, "switch main");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer, "for main");
    Ok(())
}

#[test]
fn mentioning_an_agent_never_switches_or_sends() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "compare with @so");
    assert!(screen(&app, 100, 30)?.contains("AGENTS"));
    assert!(
        !press(&mut app, KeyCode::Enter)
            .iter()
            .any(|e| matches!(e, Effect::Submit { .. }))
    );
    assert_eq!(app.composer, "compare with @sora ");
    assert_eq!(app.selected.as_str(), "main");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Submit {
            request: Request::Submit { agent, .. },
            ..
        }] if agent.is_main()
    ));
    Ok(())
}

#[test]
fn asking_for_help_sends_a_delegation_and_stays_here() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "@so");
    press(&mut app, KeyCode::Right);
    assert!(screen(&app, 100, 30)?.contains("Ask for help"));
    press(&mut app, KeyCode::Enter);
    assert_eq!(
        app.composer.helper.as_ref().map(AgentName::as_str),
        Some("sora")
    );
    assert!(app.composer.is_empty());
    type_text(&mut app, "list the tables");
    assert!(screen(&app, 100, 30)?.contains("ask "));
    let effects = press(&mut app, KeyCode::Enter);
    let [
        Effect::Submit {
            request:
                Request::Delegate {
                    agent,
                    helper,
                    text,
                    ..
                },
            ..
        },
    ] = effects.as_slice()
    else {
        return Err("no delegation".into());
    };
    assert_eq!(
        (agent.as_str(), helper.as_str(), text.as_str()),
        ("main", "sora", "list the tables")
    );
    app.update(Msg::Submitted(Ok(RunId::new(Uuid::nil()))));
    assert!(app.composer.is_empty() && app.composer.helper.is_none());
    assert_eq!(app.selected.as_str(), "main");
    Ok(())
}

#[test]
fn escape_closes_suggestions_and_keeps_the_text() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "/set");
    assert!(screen(&app, 100, 30)?.contains("ACTIONS"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer, "/set");
    assert!(!screen(&app, 100, 30)?.contains("ACTIONS"));
    for width in [1, 20, 40, 200] {
        screen(&app, width, 8)?;
    }
    Ok(())
}

#[test]
fn new_agent_form_validates_and_slash_new_prefills_it() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "new mori Help me");
    press(&mut app, KeyCode::Enter);
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Create { .. }]));

    press(&mut app, KeyCode::Esc);
    app.update(Msg::Click(crate::tui::app::Click::View(View::Team)));
    assert_eq!(app.view, View::Team);
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Enter);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::NewAgent(form)) if form.error.is_some()));
    Ok(())
}

#[test]
fn escape_keeps_typed_words_and_only_leaves_the_rename() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "mail ");
    press(&mut app, KeyCode::Char('@'));
    type_text(&mut app, "bob");
    press(&mut app, KeyCode::Esc);
    assert!(app.composer == "mail @bob" && app.overlay.is_none());

    app.composer.clear();
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "sessions");
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Chats(
        String::new(),
        false,
        Ok(vec![SessionView {
            id: SessionId::new(Uuid::from_u128(3)),
            agent: AgentName::main(),
            title: "old title".into(),
            tasks: 1,
            updated_at: protocol::Timestamp(0),
            current: true,
            archived: false,
            excerpt: None,
        }]),
    ));
    press(&mut app, KeyCode::Down);
    control(&mut app, 'e');
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, 90, 30)?.contains("old title"));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
    Ok(())
}

#[test]
fn a_late_reply_to_an_earlier_search_does_not_replace_the_current_one() -> TestResult {
    let session = |title: &str| SessionView {
        id: SessionId::new(Uuid::from_u128(3)),
        agent: AgentName::main(),
        title: title.into(),
        tasks: 1,
        updated_at: protocol::Timestamp(0),
        current: true,
        archived: false,
        excerpt: None,
    };
    let mut app = app()?;
    control(&mut app, 'k');
    type_text(&mut app, "zan");
    for (query, title) in [
        ("z", "first"),
        ("zan", "right words"),
        ("za", "stale words"),
    ] {
        app.update(Msg::Found(
            query.into(),
            protocol::SearchScope::Everything,
            Ok(Box::new(protocol::SearchView {
                sessions: vec![session(title)],
                ..Default::default()
            })),
        ));
    }
    assert!(screen(&app, 90, 30)?.contains("right words"));

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "sessions");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "ab");
    for (query, title) in [("ab", "right words"), ("a", "stale words")] {
        app.update(Msg::Chats(query.into(), false, Ok(vec![session(title)])));
    }
    assert!(screen(&app, 90, 30)?.contains("right words"));
    Ok(())
}

#[test]
fn a_starter_fills_the_composer_and_sends_nothing() -> TestResult {
    let mut app = app()?;
    assert!(screen(&app, 120, 40)?.contains("START WITH"));
    assert!(press(&mut app, KeyCode::Down).is_empty());
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        !effects.iter().any(|e| matches!(e, Effect::Submit { .. })),
        "{effects:?}"
    );
    assert_eq!(app.composer, crate::tui::welcome::STARTERS[0].0);
    Ok(())
}

#[test]
fn a_report_offers_to_talk_to_the_helper_or_have_it_summed_up() -> TestResult {
    let mut app = app()?;
    app.conversation = vec![said(
        RunId::new(Uuid::from_u128(1)),
        Some(protocol::ReportView {
            helper: AgentName::try_from("sora".to_owned())?,
            run: RunId::new(Uuid::from_u128(2)),
            outdated: true,
        }),
    )];
    let shown = screen(&app, 110, 30)?;
    for expected in [
        "reported back",
        "outdated",
        "Talk to sora",
        "See what it did",
        "Open in activity",
    ] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.composer.to_string().contains("@sora"));
    assert!(
        app.notice
            .as_deref()
            .is_some_and(|notice| notice.contains("nothing was sent"))
    );
    Ok(())
}

#[test]
fn leaving_the_goal_card_gives_the_text_back() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = app()?;
    type_text(&mut app, "/goal find the codeword");
    press(&mut app, KeyCode::Enter);
    assert!(matches!(app.overlay, Some(Overlay::Goal { .. })));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer.to_string(), "/goal find the codeword");
    let shown = screen(&app, 110, 34)?;
    assert!(shown.contains("find the codeword"), "{shown}");
    Ok(())
}

#[test]
fn ctrl_u_and_ctrl_w_erase_in_every_single_line_field() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = app()?;
    app.overlay = Some(Overlay::YourName("Ada King Lovelace".to_owned()));
    control(&mut app, 'w');
    assert!(matches!(&app.overlay, Some(Overlay::YourName(name)) if name == "Ada King "));
    control(&mut app, 'u');
    assert!(matches!(&app.overlay, Some(Overlay::YourName(name)) if name.is_empty()));
    app.overlay = None;
    app.view = View::Memory;
    alt(&mut app, 'a');
    type_text(&mut app, "naïve words here");
    control(&mut app, 'w');
    let typed = |app: &App| app.memory.typing.as_ref().map(|(_, text)| text.clone());
    assert_eq!(typed(&app).as_deref(), Some("naïve words "));
    control(&mut app, 'u');
    assert_eq!(typed(&app).as_deref(), Some(""));
    Ok(())
}

#[test]
fn only_one_content_search_runs_at_a_time_and_the_newest_text_goes_next() -> TestResult {
    let searches = |effects: &[Effect]| {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Search { query, .. } => Some(query.clone()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let mut app = app()?;
    control(&mut app, 'k');
    let mut sent = Vec::new();
    for letter in "token".chars() {
        sent.extend(searches(&press(&mut app, KeyCode::Char(letter))));
    }
    assert_eq!(sent, ["to"]);
    let next = app.update(Msg::Found(
        "to".into(),
        protocol::SearchScope::Everything,
        Ok(Box::default()),
    ));
    assert_eq!(searches(&next), ["token"]);
    Ok(())
}

#[test]
fn slash_now_sends_a_message_ahead_and_a_plain_one_waits_its_turn() -> TestResult {
    let sent = |effects: &[Effect]| match effects {
        [
            Effect::Submit {
                request: Request::Submit { text, now, .. },
                ..
            },
            ..,
        ] => Some((text.as_str().to_owned(), *now)),
        _ => None,
    };
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "now how long left?");
    let first = press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&first), Some(("how long left?".to_owned(), true)));
    app.sending = false;
    app.composer.set(String::new());
    type_text(&mut app, "and add tests");
    let second = press(&mut app, KeyCode::Enter);
    assert_eq!(sent(&second), Some(("and add tests".to_owned(), false)));
    Ok(())
}

#[test]
fn a_saved_step_that_failed_is_not_marked_done() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(1));
    let mut turn = said(run, None);
    turn.role = protocol::Role::Assistant;
    turn.run_status = RunState::Completed;
    turn.tools = vec![r#"calculator {"expression":"6*7"}"#.into()];
    turn.failed = vec![protocol::FailedCall {
        at: 0,
        why: "the file is read-only".into(),
    }];
    app.conversation = vec![turn];
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("x calculator") || shown.contains("✗ calculator"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn slash_now_alone_moves_the_waiting_message_ahead() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(4));
    app.runs = vec![protocol::RunView {
        goal: false,
        left_out: Vec::new(),
        unshown: false,
        cut: false,
        check: None,
        id: run,
        agent: AgentName::main(),
        input: "how far are you?".into(),
        status: RunState::Queued,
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
        outdated: false,
        kept: None,
    }];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "now");
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(sent.as_slice(), [Effect::Send(Request::Hurry { run: moved })] if *moved == run)
    );
    Ok(())
}

#[test]
fn a_busy_model_offers_to_wait_switch_or_stop() -> TestResult {
    let id = RunId::new(Uuid::from_u128(1));
    let why = "the model server is busy or rate limited (HTTP 429)";
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Failed)?;
    run.error = Some(why.to_owned());
    app.runs = vec![run];
    let mut asked = said(id, None);
    asked.role = Role::User;
    asked.content = "what port is it".to_owned();
    asked.run_status = RunState::Failed;
    app.conversation = vec![asked.clone()];
    let shown = screen(&app, 110, 30)?;
    for expected in ["The model is busy", "Try again", "Switch model"] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    press(&mut app, KeyCode::Right);
    let effects = press(&mut app, KeyCode::Enter);
    assert_eq!(
        sent(submitted(&effects)).map(|sent| sent.2),
        Some("what port is it")
    );

    let mut run = task(1, "main", RunState::Running)?;
    run.waiting = Some("the model server is busy; trying again shortly".to_owned());
    app.runs = vec![run];
    app.conversation[0].run_status = RunState::Running;
    app.live.entry(id).or_default().busy = 2;
    assert!(!screen(&app, 110, 30)?.contains("Keep trying"));
    app.live.entry(id).or_default().busy = 3;
    assert!(screen(&app, 110, 30)?.contains("Keep trying"));
    for _ in 0..3 {
        press(&mut app, KeyCode::Right);
    }
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(effects.as_slice(), [Effect::Send(Request::Cancel { run })] if *run == id),
        "{effects:?}"
    );

    app.runs[0].goal = true;
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    let shown = screen(&app, 110, 30)?;
    assert!(shown.contains("/goal what port is it"), "{shown}");
    Ok(())
}

#[test]
fn a_busy_card_leaves_undo_within_reach_of_the_arrows() -> TestResult {
    let id = RunId::new(Uuid::from_u128(1));
    let mut app = app()?;
    let mut run = task(1, "main", RunState::Failed)?;
    run.error = Some("the model server is busy or rate limited (HTTP 429)".to_owned());
    run.changed = 1;
    run.files = vec!["src/a.rs".into()];
    run.draft = Some(protocol::DraftState::Applied);
    app.runs = vec![run];
    let mut asked = said(id, None);
    asked.role = Role::User;
    asked.run_status = RunState::Failed;
    app.conversation = vec![asked];
    let shown = screen(&app, 110, 30)?;
    assert!(shown.contains("Undo its changes"), "{shown}");
    assert_eq!(shown.matches("left/right").count(), 1, "{shown}");
    for _ in 0..3 {
        press(&mut app, KeyCode::Right);
    }
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(effects.as_slice(), [Effect::UndoPreview(run)] if *run == id),
        "{effects:?}"
    );
    Ok(())
}

#[test]
fn a_command_ren_fills_in_stays_a_command() -> TestResult {
    let mut app = app()?;
    type_text(&mut app, "/goal");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "find the codeword");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        effects.is_empty(),
        "nothing is sent to the model: {effects:?}"
    );
    assert!(matches!(app.overlay, Some(Overlay::Goal { .. })));
    press(&mut app, KeyCode::Esc);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(matches!(app.overlay, Some(Overlay::Goal { .. })));
    Ok(())
}

#[test]
fn a_saved_command_draft_is_still_a_command_after_reopening()
-> Result<(), Box<dyn std::error::Error>> {
    let mut before = app()?;
    type_text(&mut before, "/goal find the codeword");
    let saved = serde_json::to_string(&before.place())?;

    let mut after = app()?;
    after.restore(serde_json::from_str(&saved)?);
    assert_eq!(after.composer.to_string(), "/goal find the codeword");
    let sent = press(&mut after, KeyCode::Enter);
    assert!(sent.is_empty(), "{sent:?}");
    assert!(matches!(after.overlay, Some(Overlay::Goal { .. })));
    Ok(())
}

#[test]
fn a_failed_edit_says_which_file_and_why_and_a_group_names_its_files() -> TestResult {
    let mut app = app()?;
    let mut turn = said(RunId::new(Uuid::from_u128(1)), None);
    turn.tools = vec![
        r#"create_file {"path":"index.html"}"#.into(),
        r#"create_file {"path":"style.css"}"#.into(),
        r#"edit_file {"path":"src/lib.rs"}"#.into(),
    ];
    turn.failed = vec![protocol::FailedCall {
        at: 2,
        why: "the old text was not found".into(),
    }];
    app.conversation = vec![turn];
    let shown = screen(&app, 100, 30)?;
    for text in [
        "created index.html, style.css",
        "could not edit src/lib.rs",
        "the old text was not found",
    ] {
        assert!(shown.contains(text), "{text}: {shown}");
    }
    Ok(())
}
