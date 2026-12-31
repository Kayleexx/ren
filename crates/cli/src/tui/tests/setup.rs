use super::*;

#[test]
fn onboarding_is_its_own_screen_with_one_step_per_choice() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    app.update(Msg::Discovered(Ok(found(Some("may be too large")))));
    let first = screen(&app, 90, 30)?;
    for expected in [
        "Use a local model",
        "Connect a provider",
        "Explore first",
        "Ollama detected",
    ] {
        assert!(first.contains(expected), "{expected}\n{first}");
    }
    assert!(first.contains("may be too large"));
    assert!(!first.contains("Another address"), "{first}");
    // Nothing of the workspace shows behind it.
    assert!(!first.contains("memory") && !first.contains("read-only"));

    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 90, 30)?.contains("which local model?"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Probe(_)]));
    app.update(Msg::Probed(Err(ClientError::Timeout)));
    assert!(screen(&app, 90, 30)?.contains("which local model?"));

    // A server of one's own is the last entry among the local models.
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "http://127.0.0.1:9999/v1");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "some-model");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Probed(Err(ClientError::Timeout)));
    // A failed check keeps what was typed.
    assert!(screen(&app, 90, 30)?.contains("some-model"));
    for _ in 0..3 {
        press(&mut app, KeyCode::Esc);
    }
    assert!(app.quit);
    Ok(())
}

#[test]
fn downloads_ask_first_can_be_cancelled_and_never_offer_what_cannot_run() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    app.update(Msg::Discovered(Ok(found(None))));
    let quick = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(quick.as_slice(), [Effect::Probe(_)]),
        "an installed model is checked at once"
    );
    press(&mut app, KeyCode::Esc);
    app.update(Msg::Discovered(Err(ClientError::Timeout)));
    let list = screen(&app, 100, 32)?;
    assert!(
        list.contains("did not answer") || list.contains("time"),
        "{list}"
    );
    for expected in [
        "INSTALLED",
        "small:3b",
        "CAN BE DOWNLOADED",
        "won't run here",
    ] {
        assert!(list.contains(expected), "{expected}\n{list}");
    }
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Up);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 100, 32)?.contains("Pick one marked recommended"));

    press(&mut app, KeyCode::Home);
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "small");
    let narrowed = screen(&app, 100, 32)?;
    assert!(
        narrowed.contains("license") && !narrowed.contains("huge:70b"),
        "{narrowed}"
    );
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 100, 32)?.contains("download small:3b?"));
    let started = press(&mut app, KeyCode::Enter);
    assert!(matches!(started.as_slice(), [Effect::Pull(name)] if name == "small:3b"));
    app.update(Msg::Progress(PullProgress {
        completed: 1_000_000_000,
        total: 2_000_000_000,
    }));
    assert!(screen(&app, 100, 32)?.contains("50%"));
    let cancelled = press(&mut app, KeyCode::Esc);
    assert!(matches!(cancelled.as_slice(), [Effect::CancelPull]));
    // A late result of the cancelled download changes nothing.
    assert!(app.update(Msg::Pulled(Ok(()))).is_empty());

    press(&mut app, KeyCode::Enter);
    let checked = app.update(Msg::Pulled(Ok(())));
    assert!(matches!(checked.first(), Some(Effect::Probe(_))));
    for _ in 0..3 {
        press(&mut app, KeyCode::Esc);
    }
    for _ in 0..2 {
        press(&mut app, KeyCode::Down);
    }
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::SavePrefs]
    ));
    assert!(!app.quit && app.exploring && app.overlay.is_none());
    assert!(app.prefs.explore, "the choice to look around is remembered");
    Ok(())
}

#[test]
fn settings_change_appearance_and_play_never_reaches_the_daemon() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 90, 30)?;
    for expected in [
        "theme",
        "the cat",
        "animations",
        "WHO DOES THE THINKING",
        "privacy",
    ] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::SavePrefs]
    ));
    assert_eq!(app.prefs.theme.label(), "light");
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Esc);
    assert!(!app.prefs.mascot && !screen(&app, 90, 30)?.contains("/\\_/\\"));

    for action in ["pat", "feed", "boop", "dance", "sleep"] {
        press(&mut app, KeyCode::Char('/'));
        type_text(&mut app, action);
        assert!(press(&mut app, KeyCode::Enter).is_empty(), "{action}");
        assert!(app.overlay.is_none() && app.composer.is_empty());
    }
    Ok(())
}

#[test]
fn reduced_motion_from_the_environment_is_never_saved() -> TestResult {
    let mut app = app()?;
    app.load_prefs(Default::default(), true);
    press(&mut app, KeyCode::Tab);
    assert!(app.pet.still && app.prefs.motion && app.slid.is_none());
    for _ in 0..2 {
        press(&mut app, KeyCode::Esc);
        control(&mut app, 'k');
        type_text(&mut app, "quiet");
        press(&mut app, KeyCode::Enter);
        assert!(app.pet.still);
    }
    assert!(app.prefs.motion);
    Ok(())
}

#[test]
fn setting_up_later_opens_the_workspace_and_asks_for_a_model_when_needed() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    let home = screen(&app, 120, 40)?;
    assert!(
        home.contains("meet main.") && home.contains("no model yet"),
        "{home}"
    );
    app.update(Msg::Click(crate::tui::app::Click::View(View::Team)));
    assert!(screen(&app, 80, 24)?.contains("main is created when you choose a model"));
    let asked = press(&mut app, KeyCode::Char('+'));
    assert!(matches!(asked.as_slice(), [Effect::Discover { .. }]));
    assert!(screen(&app, 80, 24)?.contains("before creating agents"));
    // Leaving setup returns to the workspace instead of quitting.
    press(&mut app, KeyCode::Esc);
    assert!(!app.quit && app.overlay.is_none());

    app.show(View::Work);
    type_text(&mut app, "hello");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 24)?.contains("Your draft is kept"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer, "hello");
    Ok(())
}

#[test]
fn providers_are_searchable_and_the_key_is_never_shown_or_kept() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    let all = screen(&app, 100, 36)?;
    for name in [
        "Anthropic",
        "OpenAI",
        "Google Gemini",
        "DeepSeek",
        "OpenRouter",
        "Groq",
        "Mistral",
        "Another address",
    ] {
        assert!(all.contains(name), "{name}\n{all}");
    }
    // Typing narrows the list, including letters that are shortcuts elsewhere.
    app.prefs.vim = true;
    type_text(&mut app, "rout");
    assert!(!screen(&app, 100, 36)?.contains("Anthropic"));
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "sk-secret-value");
    let entry = screen(&app, 100, 36)?;
    assert!(
        entry.contains("***") && !entry.contains("sk-secret"),
        "{entry}"
    );
    assert!(entry.contains("openrouter.ai") && entry.contains("may cost money"));
    let asked = press(&mut app, KeyCode::Enter);
    assert!(!format!("{asked:?}").contains("sk-secret"));
    assert!(matches!(
        asked.as_slice(),
        [Effect::Connect { refresh: true, .. }]
    ));
    app.update(Msg::Listed(Err(ClientError::Timeout)));
    // Going back to the key never brings it back.
    assert!(!screen(&app, 100, 36)?.contains('*'));
    press(&mut app, KeyCode::Enter);

    let model = |id: &str, price| RemoteModel {
        id: id.into(),
        name: None,
        context_tokens: Some(128_000),
        max_output_tokens: None,
        tools: Some(true),
        price,
    };
    let access = HostedProvider {
        endpoint: Endpoint::try_from("https://openrouter.ai/api/v1".to_owned())?,
        server: ServerKind::Generic,
        api_key_env: None,
        stored_key: true,
    };
    let list = ModelList {
        models: vec![
            model(
                "a/paid",
                Price::Paid {
                    input: 2_000_000,
                    output: 10_000_000,
                },
            ),
            model("b/free", Price::Free),
            model("c/unknown", Price::Unknown),
        ],
        fetched_at: 0,
        sign_in: None,
    };
    app.update(Msg::Listed(Ok((access, list))));
    let models = screen(&app, 100, 36)?;
    for expected in [
        "reading $2.00, writing $10.00",
        "free",
        "c/unknown",
        "holds about 128k tokens",
    ] {
        assert!(models.contains(expected), "{expected}\n{models}");
    }
    press(&mut app, KeyCode::Tab);
    let free = screen(&app, 100, 36)?;
    assert!(free.contains("b/free"));
    assert!(
        !free.contains("a/paid") && !free.contains("c/unknown"),
        "{free}"
    );
    let chosen = press(&mut app, KeyCode::Enter);
    let [
        Effect::Probe(ModelSettings::OpenaiCompatible {
            name, stored_key, ..
        }),
    ] = chosen.as_slice()
    else {
        return Err(format!("{chosen:?}").into());
    };
    assert!(name.as_str() == "b/free" && *stored_key);
    Ok(())
}

#[test]
fn a_local_model_that_cannot_keep_up_is_pointed_out_but_never_replaced() -> TestResult {
    let mut app = app()?;
    let local = ModelSettings::OpenaiCompatible {
        name: "big".to_owned().try_into()?,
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
    if let Some(workspace) = &mut app.workspace {
        workspace.model = local.clone();
    }
    app.runs = vec![protocol::RunView {
        id: RunId::new(Uuid::from_u128(1)),
        agent: AgentName::main(),
        input: "q".into(),
        status: RunState::Running,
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
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("/model: lighter model or provider"),
        "{shown}"
    );
    assert!(app.workspace.as_ref().is_some_and(|w| w.model == local));
    let silent = Some("the local model has not replied for over a minute");
    assert_ne!(app.struggling(), silent, "this window has only just opened");
    app.pet.now += std::time::Duration::from_secs(61);
    assert_eq!(app.struggling(), silent);
    // Waiting on the user or another agent is not the model's fault.
    app.runs[0].waiting = Some("waiting for your permission".to_owned());
    assert!(app.struggling().is_none());
    app.runs[0].waiting = None;
    let reason = Some("running python3 -m pytest".to_owned());
    app.update(Msg::Update(
        app.runs[0].id,
        protocol::Update::Waiting { reason },
    ));
    assert!(app.struggling().is_none());
    Ok(())
}

#[test]
fn the_last_setup_screen_says_what_memory_will_cost() -> TestResult {
    for (endpoint, expected) in [
        ("http://127.0.0.1:9999/v1", "learning by itself is off"),
        ("https://models.example.com/v1", "learning by itself is off"),
        (
            "https://models.example.com/v1",
            "online at models.example.com",
        ),
    ] {
        let mut app = App::new(Start::Work(None), "/work".into());
        app.onboard();
        app.update(Msg::Discovered(Ok(found(None))));
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Probed(Ok(protocol::ModelReport {
            settings: serde_json::from_value(serde_json::json!({
                "provider": "openai-compatible", "name": "m", "endpoint": endpoint
            }))?,
            findings: vec![],
        })));
        let shown = screen(&app, 100, 32)?.replace("  ", " ");
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    Ok(())
}

#[test]
fn the_last_setup_screen_names_the_app_that_serves_a_local_model() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    app.update(Msg::Discovered(Ok(found(None))));
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Probed(Ok(protocol::ModelReport {
        settings: serde_json::from_value(serde_json::json!({
            "provider": "openai-compatible", "name": "m",
            "endpoint": "http://127.0.0.1:11434/v1", "server": "ollama"
        }))?,
        findings: vec![],
    })));
    let shown = screen(&app, 100, 32)?;
    assert!(shown.contains("this computer, in Ollama"), "{shown}");
    Ok(())
}

#[test]
fn a_model_at_a_local_address_is_not_promised_to_run_here_or_be_free() -> TestResult {
    let model: ModelSettings = serde_json::from_value(serde_json::json!({
        "provider": "openai-compatible", "name": "m", "endpoint": "http://127.0.0.1:9999/v1"
    }))?;
    let mut ready = App::new(Start::Work(None), "/work".into());
    ready.onboard();
    ready.update(Msg::Discovered(Ok(found(None))));
    press(&mut ready, KeyCode::Enter);
    ready.update(Msg::Probed(Ok(protocol::ModelReport {
        settings: model.clone(),
        findings: vec![],
    })));
    let shown = screen(&ready, 100, 32)?;
    assert!(shown.contains("may pass it on"), "{shown}");

    let mut app = app()?;
    if let Some(workspace) = &mut app.workspace {
        workspace.model = model;
    }
    let shown = screen(&app, 120, 40)?;
    assert!(shown.contains("local server"), "{shown}");
    app.show(View::Team);
    let shown = screen(&app, 120, 40)?;
    assert!(shown.contains("server on this computer"), "{shown}");
    assert!(!shown.contains("runs on this computer"), "{shown}");

    let ask = crate::tui::memory::Ask {
        change: None,
        query: String::new(),
        open: None,
        graph: None,
    };
    let view = serde_json::from_value(serde_json::json!({
        "enabled": true, "mode": "off", "hosted": false, "daily_limit": 0, "used_today": 0,
        "dream_suggestions": 0, "dream_tokens": 0, "dreaming": false, "review_first": false,
        "pending": 0, "connection_proposals": 0
    }))?;
    app.ask_to_spend(Box::new(ask), &view);
    let shown = screen(&app, 100, 32)?;
    assert!(shown.contains("Tidy up memory now?"), "{shown}");
    assert!(!shown.contains("costs nothing"), "{shown}");
    Ok(())
}

#[test]
fn an_unfinished_endpoint_form_goes_back_to_the_missing_field() -> TestResult {
    let mut app = app()?;
    let form = |field| crate::tui::setup::Step::Form {
        values: ["http://127.0.0.1:1/v1".into(), String::new(), String::new()],
        field,
    };
    let mut setup = crate::tui::setup::Setup::new();
    setup.step = form(2);
    setup.key(KeyCode::Enter);
    assert!(matches!(
        setup.step,
        crate::tui::setup::Step::Form { field: 1, .. }
    ));
    app.overlay = Some(Overlay::Setup(Box::new(setup)));
    assert!(screen(&app, 100, 30)?.contains("model name must be"));
    Ok(())
}

#[test]
fn a_typed_address_may_leave_out_http_and_a_bad_one_is_returned_to() {
    let submit = |endpoint: &str| {
        let mut setup = crate::tui::setup::Setup::new();
        setup.step = crate::tui::setup::Step::Form {
            values: [endpoint.into(), "m".into(), String::new()],
            field: 2,
        };
        let effects = setup.key(KeyCode::Enter);
        (effects.len(), setup)
    };
    let (effects, _) = submit("localhost:1234/v1");
    assert_eq!(effects, 1, "the check starts");
    let (effects, setup) = submit("ftp://somewhere");
    assert_eq!(effects, 0);
    assert!(matches!(
        setup.step,
        crate::tui::setup::Step::Form { field: 0, .. }
    ));
}

#[test]
fn a_failed_check_says_why_on_the_step_it_returns_to() -> TestResult {
    let mut app = app()?;
    let mut setup = crate::tui::setup::Setup::new();
    setup.step = crate::tui::setup::Step::Form {
        values: ["http://127.0.0.1:1/v1".into(), "m".into(), String::new()],
        field: 2,
    };
    setup.key(KeyCode::Enter);
    app.overlay = Some(Overlay::Setup(Box::new(setup)));
    app.update(Msg::Probed(Err(ClientError::Timeout)));
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains(&ClientError::Timeout.to_string()) && shown.contains("web address"),
        "{shown}"
    );
    Ok(())
}

#[test]
fn the_first_screen_asks_for_a_task_and_nothing_else() -> TestResult {
    let mut app = app()?;
    app.agents.truncate(1);
    app.runs.clear();
    app.prefs.everything = false;
    for (width, height) in [(80, 24), (110, 36)] {
        let shown = screen(&app, width, height)?;
        for said in [
            "give a task",
            "review",
            "apply or discard",
            "nothing is written",
        ] {
            assert!(shown.contains(said), "{said}: {shown}");
        }
        for pushed in ["/new", "remember", "ask someone", "memory", "learn", "▀"] {
            assert!(!shown.contains(pushed), "{pushed}: {shown}");
        }
    }
    app.agents[0].edits = protocol::Permission::Allow;
    let shown = screen(&app, 80, 24)?;
    assert!(!shown.contains("nothing is written"), "{shown}");
    assert!(shown.contains("writes without review"), "{shown}");
    Ok(())
}

#[test]
fn a_chatgpt_plan_is_joined_by_signing_in_and_named_on_every_screen() -> TestResult {
    let mut app = app()?;
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char('/'),
        KeyModifiers::NONE,
    )));
    type_text(&mut app, "model");
    press(&mut app, KeyCode::Enter);
    assert!(!screen(&app, 100, 36)?.contains("Sign in with ChatGPT"));
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 100, 36)?.contains("beta: sign in and use your ChatGPT subscription"));
    type_text(&mut app, "chatgpt");
    press(&mut app, KeyCode::Enter);
    let offer = screen(&app, 100, 36)?;
    assert!(
        offer.contains("(beta)") && offer.contains("never switches to a paid key"),
        "{offer}"
    );
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::SignIn]
    ));
    app.update(Msg::SigningIn("https://auth.example/x".to_owned()));
    assert!(screen(&app, 100, 36)?.contains("Finish signing in in your browser"));
    assert!(matches!(
        alt(&mut app, 'c').as_slice(),
        [Effect::Copy(link)] if link == "https://auth.example/x"
    ));
    app.update(Msg::Listed(Err(ClientError::Timeout)));
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::SignIn]
    ));
    let access = HostedProvider {
        endpoint: Endpoint::try_from("https://api.openai.com/v1".to_owned())?,
        server: ServerKind::Chatgpt,
        api_key_env: None,
        stored_key: false,
    };
    let list = ModelList {
        models: vec![RemoteModel {
            id: "gpt-x".into(),
            name: Some("GPT X".into()),
            context_tokens: None,
            max_output_tokens: None,
            tools: None,
            price: Price::Plan,
        }],
        fetched_at: 0,
        sign_in: None,
    };
    app.update(Msg::Listed(Ok((access, list))));
    let models = screen(&app, 100, 36)?;
    assert!(
        models.contains("GPT X") && models.contains("part of your ChatGPT plan"),
        "{models}"
    );
    let chosen = press(&mut app, KeyCode::Enter);
    let [Effect::Probe(model)] = chosen.as_slice() else {
        return Err(format!("{chosen:?}").into());
    };
    assert!(model.uses_plan() && model.validate().is_ok() && !model.is_local());
    assert_eq!(model.describe(), "gpt-x on your ChatGPT plan");
    let model = model.clone();
    app.update(Msg::Probed(Ok(protocol::ModelReport {
        settings: model.clone(),
        findings: Vec::new(),
    })));
    let ready = screen(&app, 100, 36)?;
    assert!(
        ready.contains("your ChatGPT plan") && !ready.contains("may charge you"),
        "{ready}"
    );
    press(&mut app, KeyCode::Esc);
    assert!(matches!(
        press(&mut app, KeyCode::F(8)).as_slice(),
        [Effect::SignOut]
    ));
    app.update(Msg::SignedOut(Ok(true)));
    assert!(screen(&app, 100, 36)?.contains("Signed out of ChatGPT"));
    if let Some(workspace) = &mut app.workspace {
        workspace.model = model;
    }
    app.overlay = None;
    assert!(screen(&app, 120, 36)?.contains("ChatGPT plan"));
    Ok(())
}

fn looking_around() -> App {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.exploring = true;
    app.home = true;
    app
}

#[test]
fn a_message_without_a_model_shows_a_labelled_example_and_is_kept() -> TestResult {
    let mut app = looking_around();
    type_text(&mut app, "how does this work");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(app.overlay.is_none(), "it went back to choosing a model");
    assert!(app.runs.is_empty() && app.workspace.is_none());
    for (width, height) in [(130, 44), (90, 60)] {
        let shown = screen(&app, width, height)?;
        for expected in [
            "example, not live",
            "This is a prepared example",
            "No model ran",
            "for \"timeout\"",
            "how does this work",
            "/model",
        ] {
            assert!(shown.contains(expected), "{expected}\n{shown}");
        }
    }
    let small = screen(&app, 60, 16)?;
    assert!(small.contains("example, not live"), "{small}");

    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Discover { .. }]));
    assert!(screen(&app, 90, 30)?.contains("Use a local model"));
    assert_eq!(app.composer.to_string(), "how does this work");

    let opened = self::app()?.workspace.ok_or("no workspace")?;
    app.update(Msg::Resolved(Ok(opened)));
    assert!(app.conversation.is_empty(), "the example stayed");
    Ok(())
}

#[test]
fn the_first_screen_says_what_runs_in_the_background_and_how_to_stop_it() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    for (width, height) in [(130, 40), (90, 30), (80, 24)] {
        let shown = screen(&app, width, height)?;
        assert!(shown.contains("rend"), "{shown}");
        assert!(shown.contains("ren shutdown"), "{shown}");
    }
    let mut later = self::app()?;
    later.onboard();
    assert!(!screen(&later, 90, 30)?.contains("ren shutdown"));
    Ok(())
}

#[test]
fn a_new_folder_is_named_and_asked_about_before_ren_uses_it() -> TestResult {
    let known = app()?.workspace.ok_or("no workspace")?;
    let mut app = App::new(Start::Work(None), "/elsewhere/clone".into());
    app.new_folder(known.clone());
    let shown = screen(&app, 80, 24)?;
    for expected in ["use ren in this folder?", "/elsewhere/clone", "Yes, with"] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    assert!(!shown.contains("/work"), "{shown}");
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Setup(model)] if *model == known.model
    ));

    app.new_folder(known);
    press(&mut app, KeyCode::Down);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 80, 24)?.contains("where should your agents think?"));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(app.quit, "nothing is set up without a yes");
    Ok(())
}

#[test]
fn a_key_typed_where_a_variable_name_goes_is_never_shown_or_used() -> TestResult {
    for key in [
        "sk-proj-abc123def456ghi789",
        "gsk_abcDEF123456ghiJKL789",
        "hf_abcdefghijklmnopqrst",
        concat!("AKIA", "1234567890ABCDEF"),
    ] {
        let mut app = App::new(Start::Work(None), "/work".into());
        app.onboard();
        app.update(Msg::Discovered(Ok(found(None))));
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        press(&mut app, KeyCode::End);
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "https://models.example/v1");
        press(&mut app, KeyCode::Enter);
        type_text(&mut app, "some-model");
        press(&mut app, KeyCode::Enter);
        app.update(Msg::Paste(key.to_owned()));
        let shown = screen(&app, 100, 32)?;
        assert!(
            shown.contains("some-model") && shown.contains("****"),
            "{shown}"
        );
        assert!(!shown.contains(&key[..6]), "{shown}");
        assert!(press(&mut app, KeyCode::Enter).is_empty(), "{key} was used");
        let shown = screen(&app, 100, 32)?;
        assert!(shown.contains("not the key itself"), "{shown}");
        assert!(
            !shown.contains("****") && !shown.contains(&key[..6]),
            "{shown}"
        );
        type_text(&mut app, "MODEL_KEY");
        assert!(screen(&app, 100, 32)?.contains("MODEL_KEY"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter).as_slice(),
            [Effect::Probe(_)]
        ));
    }
    Ok(())
}

#[test]
fn claude_code_asks_before_using_a_paid_key_instead_of_the_plan() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "model");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "plan");
    let both = screen(&app, 80, 24)?;
    assert!(
        both.contains("ChatGPT plan") && both.contains("beta: your Claude plan, through the app"),
        "{both}"
    );
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    type_text(&mut app, "claude code");
    let asked = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        asked.as_slice(),
        [Effect::Connect { key, .. }] if key.0.is_empty()
    ));
    let access = HostedProvider {
        endpoint: Endpoint::try_from("https://claude.ai/code".to_owned())?,
        server: ServerKind::ClaudeCode,
        api_key_env: None,
        stored_key: false,
    };
    let signed = |kind, label: &str| ModelList {
        models: vec![RemoteModel {
            id: "sonnet".into(),
            name: None,
            context_tokens: None,
            max_output_tokens: None,
            tools: Some(true),
            price: Price::Unknown,
        }],
        fetched_at: 0,
        sign_in: Some(protocol::AppSignIn {
            kind,
            label: label.into(),
        }),
    };
    let key = signed(
        protocol::SignIn::ApiKey,
        "Claude Code is using an API key from ANTHROPIC_API_KEY",
    );
    app.update(Msg::Listed(Ok((access.clone(), key.clone()))));
    let choice = screen(&app, 100, 36)?;
    for said in [
        "would not use your Claude plan",
        "ANTHROPIC_API_KEY",
        "Use my Claude plan instead",
        "Use an API key anyway",
    ] {
        assert!(choice.contains(said), "{said}\n{choice}");
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 100, 36)?.contains("claude auth login"));
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Connect { .. }]
    ));
    app.update(Msg::Listed(Ok((access.clone(), key))));
    press(&mut app, KeyCode::Down);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    let chosen = press(&mut app, KeyCode::Enter);
    let [Effect::Probe(model)] = chosen.as_slice() else {
        return Err(format!("{chosen:?}").into());
    };
    assert!(model.validate().is_ok() && !model.is_local() && !model.uses_plan());
    assert_eq!(
        model.describe(),
        "sonnet through Claude Code, on an API key"
    );
    app.update(Msg::Probed(Ok(protocol::ModelReport {
        settings: model.clone(),
        findings: vec![],
    })));
    let ready = screen(&app, 100, 36)?;
    assert!(
        ready.contains("an API key: you may pay for every reply")
            && ready.contains("ask before changing a file"),
        "{ready}"
    );
    app.agents[0].edits = protocol::Permission::Allow;
    let ready = screen(&app, 100, 36)?;
    assert!(
        ready.contains("change files without asking")
            && !ready.contains("ask before changing a file"),
        "{ready}"
    );

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::F(5));
    let plan = signed(protocol::SignIn::Plan, "Claude Code is on the pro plan");
    app.update(Msg::Listed(Ok((access, plan))));
    let models = screen(&app, 100, 36)?;
    assert!(models.contains("which Claude Code model?"), "{models}");
    Ok(())
}

#[test]
fn vercel_is_found_and_the_custom_form_shows_what_goes_where() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "gateway");
    let shown = screen(&app, 100, 36)?;
    assert!(shown.contains("Vercel AI Gateway"), "{shown}");
    for _ in 0..7 {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 100, 36)?;
    assert!(
        shown.contains("https://models.example/v1") && shown.contains("MODEL_KEY"),
        "{shown}"
    );
    type_text(&mut app, "Vercel AI Gateway");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "some-model");
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 100, 36)?;
    assert!(shown.contains("should look like"), "{shown}");
    Ok(())
}

#[test]
fn a_key_variable_under_another_name_is_offered_by_name_only() {
    use crate::tui::{setup::PROVIDERS, setup_presets::lookalikes};
    let vercel = PROVIDERS.iter().position(|p| p.name == "Vercel AI Gateway");
    let vercel = vercel.unwrap_or_default();
    let names = |list: &[&str]| {
        list.iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    let have = [
        "HOME",
        "VERCEL_AI_GATEWAY_API_KEY",
        "OPENAI_API_KEY",
        "VERCEL_URL",
    ];
    assert_eq!(
        lookalikes(vercel, names(&have).into_iter()),
        names(&["VERCEL_AI_GATEWAY_API_KEY"])
    );
    let usual = ["AI_GATEWAY_API_KEY", "VERCEL_AI_GATEWAY_API_KEY"];
    assert!(lookalikes(vercel, names(&usual).into_iter()).is_empty());
}

#[test]
fn web_search_is_set_up_from_one_settings_row() {
    let Ok(mut app) = super::app() else {
        return;
    };
    app.overlay = Some(Overlay::Settings { index: 3 });
    press(&mut app, KeyCode::Enter);
    for c in "tavily".chars() {
        press(&mut app, KeyCode::Char(c));
    }
    let effects = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(
            effects.as_slice(),
            [Effect::Send(Request::SetWebSearch { service: Some(s) })] if s == "tavily"
        ),
        "{effects:?}"
    );
}

#[test]
fn the_model_list_uses_the_key_variable_already_in_use() {
    use crate::tui::setup::{PROVIDERS, Setup};
    let vercel = PROVIDERS.iter().position(|p| p.name == "Vercel AI Gateway");
    let preset = &PROVIDERS[vercel.unwrap_or_default()];
    let (Ok(name), Ok(endpoint), Ok(variable)) = (
        protocol::ModelName::try_from("small".to_owned()),
        protocol::Endpoint::try_from(preset.endpoint.to_owned()),
        protocol::EnvVarName::try_from("VERCEL_AI_GATEWAY_API_KEY".to_owned()),
    ) else {
        return;
    };
    let model = protocol::ModelSettings::openai(name, endpoint, Some(variable));
    let mut setup = Setup::change(Some(model), Vec::new());
    let effect = setup.ask_current();
    assert!(
        matches!(
            &effect,
            Some(Effect::Connect { variable: Some(v), .. }) if v == "VERCEL_AI_GATEWAY_API_KEY"
        ),
        "{effect:?}"
    );
}

#[test]
fn first_run_offers_the_model_already_loaded_before_one_to_be_loaded() -> TestResult {
    let mut found = found(None);
    let mut other = found.servers[0].clone();
    other.server = ServerKind::LmStudio;
    other.endpoint = "http://127.0.0.1:1234/v1".into();
    other.models[0].name = "loaded:9b".into();
    other.models[0].loaded = true;
    other.models[0].recommended = false;
    found.servers.push(other);
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    app.update(Msg::Discovered(Ok(found)));
    let first = screen(&app, 90, 30)?;
    assert!(first.contains("loaded:9b is installed"), "{first}");
    Ok(())
}

#[test]
fn an_address_typed_before_is_filled_in_again() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    let mut earlier = protocol::ModelSettings::openai(
        protocol::ModelName::try_from("small-model".to_owned())?,
        protocol::Endpoint::try_from("http://127.0.0.1:9999/v1".to_owned())?,
        None,
    );
    if let protocol::ModelSettings::OpenaiCompatible { server, .. } = &mut earlier {
        *server = ServerKind::Generic;
    }
    let setup = crate::tui::setup::Setup::change(None, vec![earlier]);
    app.overlay = Some(Overlay::Setup(Box::new(setup)));
    app.update(Msg::Discovered(Ok(found(Some("may be too large")))));
    press(&mut app, KeyCode::Enter);
    press(&mut app, KeyCode::End);
    press(&mut app, KeyCode::Enter);
    let form = screen(&app, 90, 30)?;
    assert!(form.contains("127.0.0.1:9999"), "{form}");
    assert!(form.contains("small-model"), "{form}");
    Ok(())
}
