use super::*;

#[test]
fn team_acts_on_the_chosen_agent() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(5, "sora", RunState::Running)?];
    app.view = View::Team;
    // A free agent is talked to.
    assert!(screen(&app, 120, 40)?.contains("enter talk"));
    alt(&mut app, 's');
    assert!(app.overlay.is_none());
    press(&mut app, KeyCode::Down);
    for (width, height) in [(120, 40), (80, 24)] {
        let shown = screen(&app, width, height)?;
        assert!(
            shown.contains("job 5") && shown.contains("s stop"),
            "{shown}"
        );
    }
    let effects = alt(&mut app, 's');
    assert!(matches!(effects.as_slice(), [Effect::Open(_)]));
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(matches!(&app.overlay, Some(Overlay::Task(page)) if page.confirming));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    app.view = View::Team;
    alt(&mut app, 't');
    assert!(screen(&app, 80, 24)?.contains("@sora"));
    Ok(())
}

#[test]
fn the_team_profile_shows_model_access_and_only_its_own_actions() -> TestResult {
    let mut app = app()?;
    let effects = app.update(Msg::Click(crate::tui::app::Click::View(View::Team)));
    assert!(effects.iter().any(
        |e| matches!(e, Effect::Permissions { agent, change: None } if agent.as_str() == "main")
    ));
    assert!(alt(&mut app, 'x').is_empty(), "asked once");
    let rule = |tool: &str, permission| protocol::PermissionView {
        tool: tool.into(),
        permission,
    };
    app.update(Msg::Permissions(
        AgentName::main(),
        Ok(vec![
            rule("read_file", protocol::Permission::Allow),
            rule("delegate", protocol::Permission::Ask),
        ]),
    ));
    let shown = screen(&app, 120, 40)?;
    for expected in [
        "+ read files",
        "ask other agents (asks first)",
        "model ",
        "enter talk",
    ] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    assert_eq!(shown.matches("enter talk").count(), 1, "{shown}");
    // The endpoint is only spelled out on request, and the server is not named.
    if let Some(workspace) = app.workspace.as_mut() {
        workspace.model = ModelSettings::OpenaiCompatible {
            name: "qwen3.5:4b".to_owned().try_into()?,
            endpoint: Endpoint::try_from("http://127.0.0.1:11434/v1".to_owned())?,
            api_key_env: None,
            stored_key: false,
            context_tokens: 8192,
            max_output_tokens: 1024,
            tools: true,
            streaming: true,
            server: ServerKind::Ollama,
            keep_alive_secs: None,
            max_concurrent: None,
            sign_in: None,
        };
    }
    let short = screen(&app, 120, 40)?;
    assert!(short.contains("model qwen3.5:4b "), "{short}");
    assert!(
        !short.contains("127.0.0.1") && !short.contains("ollama"),
        "{short}"
    );
    alt(&mut app, 'd');
    assert!(screen(&app, 120, 40)?.contains("http://127.0.0.1:11434/v1"));
    alt(&mut app, 'd');
    for (width, height) in [(30, 9), (60, 22), (100, 30), (300, 70)] {
        screen(&app, width, height)?;
    }
    let next = press(&mut app, KeyCode::Down);
    assert!(
        next.iter()
            .any(|e| matches!(e, Effect::Permissions { agent, .. } if agent.as_str() == "sora"))
    );
    for (width, height) in [(44, 18), (80, 24), (200, 60)] {
        assert!(screen(&app, width, height)?.contains("@sora"));
    }
    Ok(())
}

#[test]
fn the_agent_list_ranks_by_need_and_work_and_nests_helpers() -> TestResult {
    let mut app = app()?;
    app.agents.push(agent("mori")?);
    let mut parent = task(1, "mori", RunState::Running)?;
    parent.input = "write the guide".into();
    let mut helper = task(2, "sora", RunState::Running)?;
    helper.parent = Some(parent.id);
    app.runs = vec![parent, helper];
    beside_a_conversation(&mut app)?;

    let shown = screen(&app, 140, 36)?;
    let rows: Vec<&str> = shown
        .lines()
        .skip_while(|l| !l.contains("AGENTS"))
        .skip(1)
        .collect();
    assert!(shown.contains("AGENTS"), "{shown}");
    let listed = |name: &str| {
        rows.iter()
            .position(|l| l.chars().take(35).collect::<String>().contains(name))
    };
    assert!(
        listed("mori") < listed("main"),
        "working before idle:\n{shown}"
    );
    assert!(
        rows.iter().any(|l| l.contains("`- ") && l.contains("sora")),
        "{shown}"
    );
    assert_eq!(
        rows.iter().filter(|l| l.contains("`- ")).count(),
        1,
        "one helper, nested under its parent:\n{shown}"
    );

    control(&mut app, 't');
    assert!(!app.prefs.rail);
    assert!(!screen(&app, 140, 36)?.contains("AGENTS"));
    Ok(())
}

#[test]
fn the_agent_list_is_bounded_with_thousands_of_agents_and_complete_with_one() -> TestResult {
    let mut app = app()?;
    app.agents.truncate(1);
    beside_a_conversation(&mut app)?;
    let alone = screen(&app, 140, 36)?;
    assert!(
        alone.contains("AGENTS") && !alone.contains("more in /team"),
        "{alone}"
    );

    app.agents = (0..5_000)
        .map(|n| agent(&format!("a{n}")))
        .collect::<Result<_, _>>()?;
    app.agents.push(agent("main")?);
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("more in /team"), "{shown}");
    assert!(shown.lines().filter(|l| l.contains(" a1")).count() <= 12);

    let start = std::time::Instant::now();
    for _ in 0..20 {
        screen(&app, 140, 36)?;
    }
    assert!(start.elapsed() / 20 < std::time::Duration::from_millis(50));
    Ok(())
}

#[test]
fn the_agent_key_leaves_for_team_where_there_is_no_room_for_the_list() -> TestResult {
    let mut app = app()?;
    app.prefs.rail = true;
    answered(&mut app, &["done."]);
    screen(&app, 90, 30)?;
    control(&mut app, 't');
    assert_eq!(app.view, View::Team);
    assert!(app.prefs.rail, "nothing was hidden, so nothing is saved");
    Ok(())
}

#[test]
fn the_usage_gauge_asks_only_while_shown_and_never_twice_at_once() -> TestResult {
    let mut app = app()?;
    beside_a_conversation(&mut app)?;
    app.prefs.usage = false;
    assert!(app.sample_usage().is_none(), "switched off");
    assert!(app.next_frame(false, None).is_none_or(|d| d.as_secs() < 5));

    let effects = control(&mut app, 'k');
    drop(effects);
    press(&mut app, KeyCode::Esc);
    app.prefs.usage = true;
    assert!(matches!(app.sample_usage(), Some(Effect::Usage(None))));
    assert!(app.sample_usage().is_none(), "a request is in flight");

    let now = std::time::Instant::now();
    let reading = |ticks| crate::tui::usage::Reading {
        ticks,
        rss_kb: 2048,
        at: now + std::time::Duration::from_secs(ticks),
    };
    for (n, ticks) in [0, 2].into_iter().enumerate() {
        app.update(Msg::Usage(Ok(crate::tui::usage::Sampled {
            pid: 9,
            tui: reading(ticks),
            daemon: n.checked_sub(1).map(|_| reading(ticks)),
        })));
    }
    let shown = screen(&app, 140, 36)?;
    assert!(
        shown.contains("RUNTIME") && shown.contains("2 MB"),
        "{shown}"
    );
    assert!(shown.contains("background"), "{shown}");

    app.show(View::Team);
    assert!(app.sample_usage().is_none());
    app.show(View::Work);
    assert!(
        !screen(&app, 140, 36)?.contains("RUNTIME"),
        "readings were forgotten"
    );
    assert!(matches!(app.sample_usage(), Some(Effect::Usage(Some(9)))));
    Ok(())
}

#[test]
fn a_usage_reply_that_arrives_after_the_gauge_was_hidden_is_dropped() -> TestResult {
    let mut app = app()?;
    app.prefs.usage = true;
    beside_a_conversation(&mut app)?;
    assert!(app.sample_usage().is_some());
    app.show(View::Team);
    let now = std::time::Instant::now();
    let reading = crate::tui::usage::Reading {
        ticks: 1,
        rss_kb: 1,
        at: now,
    };
    app.update(Msg::Usage(Ok(crate::tui::usage::Sampled {
        pid: 3,
        tui: reading,
        daemon: None,
    })));
    app.show(View::Work);
    assert!(!screen(&app, 140, 36)?.contains("RUNTIME"));
    assert!(!app.usage.asked, "the next sample may be asked for");
    Ok(())
}

#[test]
fn the_footer_counts_agents_working_even_where_the_list_has_no_room() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["hi"]);
    assert!(!screen(&app, 90, 30)?.contains("working"));
    app.runs = vec![
        task(1, "sora", RunState::Running)?,
        task(2, "main", RunState::Completed)?,
    ];
    let shown = screen(&app, 90, 30)?;
    assert!(shown.contains("2 agents - 1 working"), "{shown}");
    Ok(())
}

#[test]
fn team_draws_each_agents_own_creature_and_pages_the_cards() -> TestResult {
    let mut app = app()?;
    app.agents = (0..6u8)
        .map(|n| {
            let mut one = agent(&format!("agent{n}"))?;
            one.avatar = protocol::Avatar {
                creature: n,
                ..protocol::Avatar::default()
            };
            Ok(one)
        })
        .collect::<Result<_, &'static str>>()?;
    app.pet.still = true;
    app.show(View::Team);
    let theme = unicode(&app);
    let shown = drawn(&app, &theme, 120, 40)?;
    assert!(shown.contains("1-4 of 6"), "{shown}");
    for (n, one) in app.agents.iter().take(4).enumerate() {
        let art = theme.portrait(one.avatar, app.mood(one), None, None, None);
        for row in art {
            let row = row.to_string();
            assert!(shown.contains(row.trim()), "agent{n} {row:?}\n{shown}");
        }
    }
    assert!(!shown.contains("agent4"), "offscreen cards are not built");
    for _ in 0..4 {
        press(&mut app, KeyCode::Right);
    }
    assert!(drawn(&app, &theme, 120, 40)?.contains("agent4"));
    Ok(())
}

#[test]
fn a_creature_can_be_chosen_for_a_new_agent_and_changed_later() -> TestResult {
    let mut app = app()?;
    app.show(View::Team);
    press(&mut app, KeyCode::Char('+'));
    for c in "kite".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Enter);
    for c in "watches".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    press(&mut app, KeyCode::Tab);
    assert!(screen(&app, 110, 30)?.contains("surprise me"));
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(screen(&app, 110, 30)?.contains("bunny"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(effects.iter().any(|e| matches!(e, Effect::Create { request: Request::CreateAgent { avatar: Some(avatar), .. }, .. }
        if avatar.creature == 1 && avatar.valid())));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    alt(&mut app, 'e');
    assert!(screen(&app, 110, 30)?.contains("edit agent"));
    press(&mut app, KeyCode::Char('!'));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(effects.iter().any(|e| matches!(e, Effect::Create { request: Request::EditAgent { purpose: Some(purpose), avatar: None, expected: 1, .. }, .. }
        if purpose.as_str().ends_with('!'))));
    Ok(())
}

#[test]
fn a_name_is_only_used_once_the_person_gives_one() -> TestResult {
    let mut app = app()?;
    assert!(screen(&app, 120, 36)?.contains("what are we working on?"));
    app.act("settings", "");
    for _ in 0..12 {
        press(&mut app, KeyCode::Down);
    }
    press(&mut app, KeyCode::Enter);
    for c in "Mira".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::SavePrefs]));
    assert_eq!(app.prefs.name, "Mira");
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, 120, 36)?.contains("what are we working on, Mira?"));
    Ok(())
}

#[test]
fn only_agents_that_are_really_busy_are_counted_as_working() -> TestResult {
    let mut app = app()?;
    let run = |n: u128, status| protocol::RunView {
        id: RunId::new(Uuid::from_u128(n)),
        agent: AgentName::main(),
        input: "tidy".into(),
        status,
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
    };
    app.runs = vec![run(1, RunState::Waiting)];
    assert_eq!(app.busy(), 0);
    app.runs = vec![run(1, RunState::Running), run(2, RunState::Queued)];
    assert_eq!(app.busy(), 1);
    Ok(())
}
