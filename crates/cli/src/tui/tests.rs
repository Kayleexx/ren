//! Deterministic keyboard flows and rendering against a test backend.

use super::{
    Start,
    app::{App, Effect, Msg, Overlay, Snapshot, View},
    memory::Loaded,
    theme::Theme,
    view::draw,
};
use crate::client::ClientError;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use protocol::{
    AgentId, AgentName, AgentView, Author, Discovery, Download, Endpoint, EvidenceView, Fit,
    HostedProvider, LearningView, LocalModel, LocalServer, MemoryDetail, MemoryId, MemoryKind,
    MemoryStatus, MemoryView, MessageView, ModelList, ModelSettings, Price, PullProgress,
    RemoteModel, Request, Role, RunId, ServerKind, SessionId, SessionView, Timestamp, Update,
    Urgency, WorkspaceId, WorkspaceView, state::AgentState, state::RunState,
};
use ratatui::{Terminal, backend::TestBackend};
use uuid::Uuid;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn agent(name: &str) -> Result<AgentView, &'static str> {
    Ok(AgentView {
        id: AgentId::new(Uuid::nil()),
        name: AgentName::try_from(name.to_owned())?,
        purpose: "General assistant.".into(),
        status: AgentState::Ready,
        avatar: protocol::Avatar::default(),
    })
}

fn app() -> Result<App, &'static str> {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.opened(WorkspaceView {
        id: WorkspaceId::new(Uuid::nil()),
        root: "/work".into(),
        model: ModelSettings::Mock {
            script: "/s".into(),
        },
        is_default: true,
    });
    app.agents = vec![agent("main")?, agent("sora")?];
    Ok(app)
}

fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
    app.update(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn control(app: &mut App, c: char) -> Vec<Effect> {
    app.update(Msg::Key(KeyEvent::new(
        KeyCode::Char(c),
        KeyModifiers::CONTROL,
    )))
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn screen(app: &App, width: u16, height: u16) -> Result<String, Box<dyn std::error::Error>> {
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(width, height))?;
    terminal.draw(|frame| draw(app, &theme, frame))?;
    let buffer = terminal.backend().buffer();
    Ok(buffer
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect())
}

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
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.view, View::Team);
    press(&mut app, KeyCode::Char('+'));
    press(&mut app, KeyCode::Enter);
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::NewAgent(form)) if form.error.is_some()));
    Ok(())
}

#[test]
fn renders_draft_memory_offline_and_sanitizes_output() -> TestResult {
    let mut app = app()?;
    let empty = screen(&app, 80, 24)?;
    assert!(empty.contains("what are we working on?") && empty.contains("mock (not a live model)"));

    let run = RunId::new(Uuid::from_u128(1));
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
        activity: None,
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![protocol::RunView {
            id: run,
            agent: AgentName::main(),
            input: "q".into(),
            status: RunState::Running,
            result: None,
            error: None,
            created_at: protocol::Timestamp(0),
            parent: None,
            waiting: None,
        }],
        conversation: Some(vec![MessageView {
            run,
            run_status: RunState::Running,
            role: Role::User,
            content: "evil \u{1b}[2J text".into(),
            report: None,
            tools: Vec::new(),
        }]),
    }))));
    app.update(Msg::Update(
        run,
        Update::Draft {
            text: "half an answer".into(),
        },
    ));
    let shown = screen(&app, 80, 24)?;
    assert!(shown.contains("not yet accepted") && shown.contains("half an answer"));
    assert!(!shown.contains('\u{1b}'));
    let cancel = control(&mut app, 'c');
    assert!(matches!(
        cancel.as_slice(),
        [Effect::Send(Request::Cancel { .. })]
    ));

    app.offline = true;
    assert!(screen(&app, 80, 24)?.contains("last known"));
    app.view = View::Memory;
    assert!(screen(&app, 80, 24)?.contains("asking the daemon"));
    // Tiny terminals must not panic.
    app.onboard();
    screen(&app, 20, 6)?;
    screen(&app, 4, 2)?;
    Ok(())
}

#[test]
fn history_opens_a_finished_task_and_status_is_a_screen() -> TestResult {
    let mut app = app()?;
    let finished = protocol::RunView {
        id: RunId::new(Uuid::from_u128(7)),
        agent: AgentName::try_from("sora".to_owned())?,
        input: "old question".into(),
        status: RunState::Completed,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
    };
    app.runs = vec![finished.clone()];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "history");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 24)?.contains("old question"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Open(id)] if *id == finished.id));
    app.update(Msg::Opened(Ok(report(protocol::RunView {
        result: Some("old answer".into()),
        ..finished
    }))));
    assert!(screen(&app, 80, 24)?.contains("old answer"));
    press(&mut app, KeyCode::Esc);

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "status");
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Status]));
    app.update(Msg::Status(vec!["cpus            4".into()]));
    assert!(screen(&app, 80, 24)?.contains("cpus"));
    Ok(())
}

#[test]
fn shutdown_needs_an_explicit_confirmation() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "shutdown");
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(screen(&app, 80, 24)?.contains("Stop the background daemon?"));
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

fn found(note: Option<&str>) -> Discovery {
    let servers = vec![LocalServer {
        server: ServerKind::Ollama,
        endpoint: "http://127.0.0.1:11434/v1".into(),
        models: vec![LocalModel {
            name: "tiny:latest".into(),
            size_bytes: Some(1),
            tools: Some(true),
            loaded: false,
            remote: false,
            recommended: note.is_none(),
            note: note.map(str::to_owned),
        }],
    }];
    Discovery {
        servers,
        downloads: vec![
            download("small:3b", Fit::Comfortable, true),
            download("huge:70b", Fit::TooLarge, false),
        ],
    }
}

fn download(name: &str, fit: Fit, recommended: bool) -> Download {
    Download {
        name: name.into(),
        size_bytes: 2_000_000_000,
        license: "Apache 2.0".into(),
        about: "test model".into(),
        fit,
        note: "needs about 3 GB".into(),
        recommended,
    }
}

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
    assert!(!first.contains("Custom endpoint"), "{first}");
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
fn essential_controls_stay_visible_at_every_size() -> TestResult {
    let mut app = app()?;
    for (width, height) in [(120, 40), (80, 24), (60, 18), (44, 14), (34, 10), (30, 8)] {
        let shown = screen(&app, width, height)?;
        for expected in ["work", "@main", "Message"] {
            assert!(
                shown.contains(expected),
                "{width}x{height} {expected}\n{shown}"
            );
        }
    }
    app.composer = "one\ntwo\nthree".into();
    assert!(screen(&app, 40, 12)?.contains("three"));
    app.view = View::Team;
    app.team_index = 2;
    assert!(screen(&app, 40, 12)?.contains("+ new agent"));
    app.onboard();
    let small = screen(&app, 40, 12)?;
    assert!(
        small.contains("Explore first") && small.contains("enter"),
        "{small}"
    );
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
    for _ in 0..3 {
        press(&mut app, KeyCode::Down);
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    assert!(!app.quit && app.exploring && app.overlay.is_none());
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
        "mascot",
        "animations",
        "MODELS AND PROVIDERS",
        "privacy",
    ] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    for _ in 0..3 {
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
        home.contains("have a look around.") && home.contains("no model yet"),
        "{home}"
    );
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert!(screen(&app, 80, 24)?.contains("main is created when you choose a model"));
    let asked = press(&mut app, KeyCode::Char('+'));
    assert!(matches!(asked.as_slice(), [Effect::Discover { .. }]));
    assert!(screen(&app, 80, 24)?.contains("before creating agents"));
    // Leaving setup returns to the workspace instead of quitting.
    press(&mut app, KeyCode::Esc);
    assert!(!app.quit && app.overlay.is_none());

    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.view, View::Work);
    type_text(&mut app, "hello");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 24)?.contains("Your draft is kept"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.composer, "hello");
    Ok(())
}

#[test]
fn screens_use_the_whole_terminal() -> TestResult {
    let mut app = app()?;
    for (width, height) in [(80, 24), (120, 40), (160, 50), (300, 70)] {
        for setup in [false, true] {
            if setup {
                app.onboard();
            } else {
                app.overlay = None;
            }
            let shown = screen(&app, width, height)?;
            let rows: Vec<&str> = shown.lines().collect();
            // The header reaches the right edge and the footer sits on the last row.
            let header = rows
                .iter()
                .find(|r| r.contains("ren."))
                .ok_or("no header")?;
            let used = header.trim_end().chars().count();
            assert!(used + 5 >= usize::from(width), "{width}x{height}\n{shown}");
            let last = rows.last().ok_or("no rows")?;
            assert!(!last.trim().is_empty(), "{width}x{height}\n{shown}");
        }
    }
    Ok(())
}

#[test]
fn menus_and_settings_stay_usable_on_a_tiny_terminal() -> TestResult {
    let mut app = app()?;
    control(&mut app, 'k');
    assert!(screen(&app, 30, 9)?.contains("new "));
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    for _ in 0..5 {
        press(&mut app, KeyCode::Down);
    }
    let shown = screen(&app, 30, 9)?;
    assert!(shown.contains("animations"), "{shown}");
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
        "Custom endpoint",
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
    };
    app.update(Msg::Listed(Ok((access, list))));
    let models = screen(&app, 100, 36)?;
    for expected in [
        "$2.00/$10.00 per M",
        "free",
        "price not published",
        "128k context",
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

/// `cargo test --release -p cli redraw_cost -- --ignored --nocapture`
#[test]
#[ignore = "benchmark"]
fn redraw_cost() -> TestResult {
    let mut app = app()?;
    // As much conversation as the daemon will ever send, with no two blocks alike.
    let plain: Vec<String> = (0..50)
        .map(|n| {
            (0..380)
                .map(|l| format!("- answer {n} line {l}\n"))
                .collect()
        })
        .collect();
    let rich: Vec<String> = (0..50)
        .map(|n| {
            (0..30)
                .map(|p| {
                    format!(
                        "## part {n}.{p}\n\nsome **words** and `code` here\n\n- one\n- two\n\n\
                         ```rust\nlet x = {n}{p}; // y\n```\n\n"
                    )
                })
                .collect()
        })
        .collect();
    for (name, contents) in [("plain", plain), ("markdown", rich)] {
        let contents: Vec<&str> = contents.iter().map(String::as_str).collect();
        answered(&mut app, &contents);
        let theme = Theme::detect(app.prefs.theme, false, |_| None);
        let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
        let mut time = |app: &App| -> Result<_, Box<dyn std::error::Error>> {
            let start = std::time::Instant::now();
            theme.next_frame();
            terminal.draw(|frame| draw(app, &theme, frame))?;
            Ok(start.elapsed())
        };
        let cold = time(&app)?;
        let mut warm = std::time::Duration::ZERO;
        for _ in 0..50 {
            warm += time(&app)?;
        }
        let held = theme.cache.borrow().held();
        println!(
            "{name:<9} first draw {cold:?}  later {:?}  cached lines {held}",
            warm / 50
        );
        assert!(warm / 50 < std::time::Duration::from_millis(20));
    }

    app.conversation.truncate(1);
    app.conversation[0].run_status = RunState::Running;
    let run = app.conversation[0].run;
    let theme = Theme::detect(app.prefs.theme, false, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    let start = std::time::Instant::now();
    for n in 0..2_000 {
        let text = if n % 40 == 39 { "end.\n\n" } else { "word " };
        app.update(Msg::Update(run, Update::Draft { text: text.into() }));
        theme.next_frame();
        terminal.draw(|frame| draw(&app, &theme, frame))?;
    }
    let held = theme.cache.borrow().held();
    println!(
        "stream    per token {:?}  cached lines {held}",
        start.elapsed() / 2_000
    );

    app.conversation.clear();
    app.show(View::Team);
    for count in [1, 10, 100, 1_000] {
        app.agents = (0..count)
            .map(|n| agent(&format!("a{n}")))
            .collect::<Result<_, _>>()?;
        let start = std::time::Instant::now();
        for _ in 0..100 {
            theme.next_frame();
            terminal.draw(|frame| draw(&app, &theme, frame))?;
        }
        println!("team      {count:>4} agents {:?}", start.elapsed() / 100);
    }

    app.show(View::Work);
    answered(&mut app, &["a short answer"]);
    let mut wide = Terminal::new(TestBackend::new(140, 40))?;
    for count in [3, 1_000] {
        app.agents = (0..count)
            .map(|n| agent(&format!("a{n}")))
            .collect::<Result<_, _>>()?;
        wide.draw(|frame| draw(&app, &theme, frame))?;
        let start = std::time::Instant::now();
        for _ in 0..100 {
            theme.next_frame();
            wide.draw(|frame| draw(&app, &theme, frame))?;
        }
        println!("work+list {count:>4} agents {:?}", start.elapsed() / 100);
    }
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
        })
    };
    let parent = run(1, "main", None, RunState::Waiting)?;
    let operation = protocol::OperationId::new(Uuid::from_u128(9));
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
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
        }]),
        activity: Some(protocol::ActivityView {
            cursor: protocol::EventCursor(5),
            approvals: vec![protocol::ApprovalView {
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
    let shown = screen(&app, 100, 30)?;
    assert!(shown.contains("@main needs your answer"), "{shown}");
    assert!(shown.contains("waiting on other agents"), "{shown}");
    assert!(
        shown.contains("@sora job 2") && shown.contains("working"),
        "{shown}"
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
    assert!(matches!(app.overlay, Some(Overlay::Question(_))));
    // And ctrl+d detaches without answering, as the footer says.
    assert!(control(&mut app, 'd').is_empty() && app.quit);
    app.quit = false;
    control(&mut app, 'a');
    let effects = press(&mut app, KeyCode::Char('o'));
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Decide { operation: id, decision: protocol::Decision::AllowOnce })]
            if *id == operation
    ));
    assert!(app.overlay.is_none() && app.attention.approvals().is_empty());
    assert!(screen(&app, 100, 30)?.contains("1 update while you were away"));

    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "inbox");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 100, 30)?.contains("@sora finished"));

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
    }];
    let shown = screen(&app, 100, 30)?;
    assert!(
        shown.contains("/model: lighter model or provider"),
        "{shown}"
    );
    assert!(app.workspace.as_ref().is_some_and(|w| w.model == local));
    // Waiting on the user or another agent is not the model's fault.
    app.runs[0].waiting = Some("waiting for your permission".to_owned());
    assert!(app.struggling().is_none());
    Ok(())
}

fn report(run: protocol::RunView) -> Box<protocol::RunReport> {
    Box::new(protocol::RunReport {
        redone: 0,
        reason: None,
        repairs: Vec::new(),
        spent: protocol::Spend::default(),
        run,
        attempts: 1,
        recoveries: 0,
        steps: Vec::new(),
        children: Vec::new(),
        approvals: Vec::new(),
    })
}

fn task(n: u128, agent: &str, status: RunState) -> Result<protocol::RunView, &'static str> {
    Ok(protocol::RunView {
        id: RunId::new(Uuid::from_u128(n)),
        agent: AgentName::try_from(agent.to_owned())?,
        input: format!("job {n}"),
        status,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
    })
}

#[test]
fn any_task_is_found_read_and_stopped_without_typing_an_id() -> TestResult {
    let mut app = app()?;
    app.runs = vec![
        task(2, "sora", RunState::Running)?,
        task(1, "main", RunState::Completed)?,
    ];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "history");
    press(&mut app, KeyCode::Enter);
    type_text(&mut app, "sora working");
    let shown = screen(&app, 80, 24)?;
    assert!(
        shown.contains("job 2") && !shown.contains("job 1"),
        "{shown}"
    );
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Open(id)] if *id == app.runs[0].id));

    let mut record = report(app.runs[0].clone());
    record.steps = vec![protocol::RunStep {
        label: "read_file {\"path\":\"Cargo.toml\"}".into(),
        status: "succeeded".into(),
    }];
    app.update(Msg::Opened(Ok(record.clone())));
    // Plain answer first, then what it did, then the raw record.
    let summary = screen(&app, 100, 30)?;
    assert!(summary.contains("No answer yet.") && !summary.contains("Cargo.toml"));
    press(&mut app, KeyCode::Char('d'));
    assert!(screen(&app, 100, 30)?.contains("read Cargo.toml"));
    press(&mut app, KeyCode::Char('d'));
    assert!(screen(&app, 100, 30)?.contains("attempts 1"));

    // Stopping needs Enter after asking; anything else keeps the task.
    assert!(press(&mut app, KeyCode::Char('s')).is_empty());
    assert!(screen(&app, 100, 30)?.contains("enter stop"));
    assert!(press(&mut app, KeyCode::Char('y')).is_empty());
    press(&mut app, KeyCode::Char('s'));
    // A newer record must not lose the question, and ctrl+c backs out of it.
    app.update(Msg::Opened(Ok(record)));
    assert!(control(&mut app, 'c').is_empty());
    press(&mut app, KeyCode::Char('s'));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        effects.as_slice(),
        [Effect::Send(Request::Cancel { run })] if *run == app.runs[0].id
    ));

    // A reply that arrives after the page was closed opens nothing.
    press(&mut app, KeyCode::Esc);
    app.update(Msg::Opened(Ok(report(app.runs[1].clone()))));
    assert!(app.overlay.is_none());
    // Reading a small terminal still shows the keys.
    app.overlay = Some(Overlay::History {
        query: String::new(),
        index: 0,
    });
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(screen(&app, 40, 12)?.contains("s stop"));
    Ok(())
}

#[test]
fn team_acts_on_the_chosen_agent() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(5, "sora", RunState::Running)?];
    app.view = View::Team;
    // A free agent is talked to.
    assert!(screen(&app, 120, 40)?.contains("enter talk"));
    press(&mut app, KeyCode::Char('s'));
    assert!(app.overlay.is_none());
    press(&mut app, KeyCode::Down);
    for (width, height) in [(120, 40), (80, 24)] {
        let shown = screen(&app, width, height)?;
        assert!(
            shown.contains("job 5") && shown.contains("s stop"),
            "{shown}"
        );
    }
    let effects = press(&mut app, KeyCode::Char('s'));
    assert!(matches!(effects.as_slice(), [Effect::Open(_)]));
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(matches!(&app.overlay, Some(Overlay::Task(page)) if page.confirming));
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    app.view = View::Team;
    press(&mut app, KeyCode::Char('t'));
    assert!(screen(&app, 80, 24)?.contains("@sora"));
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
        shown.contains("Ask other agents") && shown.contains("[ask]"),
        "{shown}"
    );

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
    assert!(screen(&app, 100, 30)?.contains("[ask]"));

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
fn actions_offer_only_what_can_be_done_and_open_from_any_page() -> TestResult {
    let mut app = app()?;
    assert!(app.actions("").iter().all(|(name, _)| *name != "cancel"));
    app.runs = vec![task(1, "main", RunState::Running)?];
    assert!(
        app.actions("stop")
            .iter()
            .any(|(name, _)| *name == "cancel")
    );
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "settings");
    press(&mut app, KeyCode::Enter);
    control(&mut app, 'k');
    assert!(matches!(app.overlay, Some(Overlay::Palette { .. })));
    assert!(screen(&app, 80, 24)?.contains("type an action, or anything you want to find"));
    Ok(())
}

fn answered(app: &mut App, answers: &[&str]) {
    app.conversation = (0u128..)
        .zip(answers)
        .map(|(n, content)| MessageView {
            run: RunId::new(Uuid::from_u128(n)),
            run_status: RunState::Completed,
            role: Role::Assistant,
            content: (*content).to_owned(),
            report: None,
            tools: Vec::new(),
        })
        .collect();
}

#[test]
fn reading_older_text_stays_put_while_more_arrives_and_through_a_resize() -> TestResult {
    let mut app = app()?;
    let numbered: String = (0..80).map(|n| format!("- line {n:02}\n")).collect();
    answered(&mut app, &[&numbered]);
    assert!(screen(&app, 90, 30)?.contains("line 79"));
    press(&mut app, KeyCode::PageUp);
    press(&mut app, KeyCode::PageUp);
    let first_line = |shown: &str| {
        let at = shown.find("line ").map_or(0, |at| at + 5);
        shown[at..at + 2].to_owned()
    };
    let before = screen(&app, 90, 30)?;
    assert!(!before.contains("line 79"), "{before}");
    let top = first_line(&before);

    let more = format!("{numbered}- line 80\n- line 81\n");
    answered(&mut app, &[&more, "a newer answer"]);
    let after = screen(&app, 90, 30)?;
    assert_eq!(first_line(&after), top, "{after}");
    assert_eq!(first_line(&screen(&app, 60, 30)?), top);

    // Another view and back.
    press(&mut app, KeyCode::Tab);
    screen(&app, 90, 30)?;
    press(&mut app, KeyCode::BackTab);
    assert_eq!(first_line(&screen(&app, 90, 30)?), top);

    for _ in 0..20 {
        press(&mut app, KeyCode::PageDown);
    }
    assert!(screen(&app, 90, 30)?.contains("a newer answer"));
    assert!(app.reading.anchor.get().is_none(), "back to following");
    Ok(())
}

#[test]
fn answers_and_code_blocks_are_copied_as_written_and_raw_is_a_toggle() -> TestResult {
    let mut app = app()?;
    let answer = "## Run it\n\n```sh\n\tcargo test  \n```\n";
    answered(&mut app, &["older", answer]);
    assert!(!screen(&app, 90, 30)?.contains("## Run it"));
    control(&mut app, 'r');
    assert!(screen(&app, 90, 30)?.contains("## Run it"));
    control(&mut app, 'r');

    control(&mut app, 'y');
    assert!(screen(&app, 90, 30)?.contains("code sh  cargo test"));
    let whole = press(&mut app, KeyCode::Enter);
    assert!(matches!(whole.as_slice(), [Effect::Copy(text)] if text == answer));
    control(&mut app, 'y');
    press(&mut app, KeyCode::Down);
    let code = press(&mut app, KeyCode::Enter);
    assert!(matches!(code.as_slice(), [Effect::Copy(text)] if text == "\tcargo test  \n"));
    Ok(())
}

#[test]
fn ren_is_greeted_by_key_or_click_and_the_mouse_is_left_alone_over_text() -> TestResult {
    let mut app = app()?;
    for removed in ["pat", "feed", "boop", "dance", "sleep"] {
        assert!(app.actions(removed).iter().all(|a| a.0 != removed));
    }
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let seat = theme.seat.get().ok_or("no mascot to click")?;
    assert!(seat.width > 0 && seat.height > 0 && !app.reading_text());

    answered(&mut app, &["text worth selecting"]);
    assert!(app.reading_text());
    app.pet.now += std::time::Duration::from_secs(10);
    assert!(control(&mut app, 'g').is_empty(), "greeting is cosmetic");
    Ok(())
}

#[test]
fn avatars_follow_records_hide_with_the_mascot_and_stop_for_reduced_motion() -> TestResult {
    let mut app = app()?;
    app.agents = (0..1_000)
        .map(|n| agent(&format!("a{n}")))
        .collect::<Result<_, _>>()?;
    app.show(View::Team);
    let theme = Theme::detect(app.prefs.theme, true, |name| {
        (name == "LANG").then(|| "C.UTF-8".to_owned())
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let idle = theme.due.get().ok_or("resting avatars still blink")?;
    assert!(idle >= 100, "{idle}");
    app.pet.now += std::time::Duration::from_secs(3_600);
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_none(), "nobody there: nothing moves");

    app.runs = vec![protocol::RunView {
        id: RunId::new(Uuid::from_u128(1)),
        agent: app.agents[0].name.clone(),
        input: "job".into(),
        status: RunState::Running,
        result: None,
        error: None,
        created_at: protocol::Timestamp(0),
        parent: None,
        waiting: None,
    }];
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_some());
    app.pet.still = true;
    theme.next_frame();
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    assert!(theme.due.get().is_none(), "reduced motion");

    // Without a UTF-8 locale the creatures are drawn as text faces.
    assert!(screen(&app, 120, 40)?.contains("=o.o="));
    app.prefs.mascot = false;
    assert!(!screen(&app, 120, 40)?.contains("=o.o="));
    Ok(())
}

#[test]
fn the_team_profile_shows_model_access_and_only_its_own_actions() -> TestResult {
    let mut app = app()?;
    press(&mut app, KeyCode::BackTab);
    let effects = press(&mut app, KeyCode::BackTab);
    assert!(effects.iter().any(
        |e| matches!(e, Effect::Permissions { agent, change: None } if agent.as_str() == "main")
    ));
    assert!(press(&mut app, KeyCode::Char('x')).is_empty(), "asked once");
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
        };
    }
    let short = screen(&app, 120, 40)?;
    assert!(short.contains("model qwen3.5:4b "), "{short}");
    assert!(
        !short.contains("127.0.0.1") && !short.contains("ollama"),
        "{short}"
    );
    press(&mut app, KeyCode::Char('d'));
    assert!(screen(&app, 120, 40)?.contains("http://127.0.0.1:11434/v1"));
    press(&mut app, KeyCode::Char('d'));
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
fn a_conversation_names_the_greeting_key_until_it_is_used() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["hello there"]);
    assert!(screen(&app, 140, 40)?.contains("ctrl+g says hi"));
    control(&mut app, 'g');
    app.pet.now += std::time::Duration::from_secs(60);
    assert!(!screen(&app, 140, 40)?.contains("ctrl+g says hi"));
    Ok(())
}

fn remembered(app: &mut App, status: MemoryStatus) -> TestResult {
    let note = MemoryView {
        id: MemoryId::new(Uuid::from_u128(7)),
        revision: 3,
        kind: MemoryKind::Fact,
        urgency: Urgency::Knowledge,
        status,
        owner: Some(AgentName::main()),
        content: "The database is SQLite\u{1b}]0;x\u{7}".to_owned(),
        topics: vec!["storage".to_owned()],
        author: Author::Learned,
        updated_at: Timestamp(0),
        replaces: None,
    };
    let loaded = Loaded {
        query: app.memory.query.clone(),
        notes: vec![note.clone()],
        changes: Vec::new(),
        learning: LearningView {
            enabled: true,
            pending: 1,
            last_error: None,
        },
        detail: Some(Box::new(MemoryDetail {
            memory: note,
            revisions: Vec::new(),
            evidence: vec![EvidenceView {
                revision: 3,
                run: None,
                source: "you wrote this".to_owned(),
                quote: None,
                observed_at: Timestamp(0),
            }],
            used_by: Vec::new(),
        })),
    };
    app.update(Msg::Memory(Ok(Box::new(loaded))));
    Ok(())
}

/// The change an effect asks the daemon for.
fn change(effects: &[Effect]) -> Option<&Request> {
    effects.iter().find_map(|effect| match effect {
        Effect::Memory(ask) => ask.change.as_deref(),
        _ => None,
    })
}

#[test]
fn memory_changes_name_the_revision_on_screen_and_forgetting_needs_enter() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    let opened = app.update(Msg::Tick);
    assert!(opened.iter().any(|e| matches!(e, Effect::Memory(_))));
    remembered(&mut app, MemoryStatus::Current)?;
    let list = screen(&app, 100, 30)?;
    assert!(list.contains("The database is SQLite"), "{list}");
    assert!(
        list.contains("learning on") && !list.contains('\u{1b}'),
        "{list}"
    );

    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 100, 30)?.contains("you wrote this"));
    press(&mut app, KeyCode::Char('e'));
    type_text(&mut app, "!");
    let sent = press(&mut app, KeyCode::Enter);
    assert!(
        matches!(change(&sent), Some(Request::Revise { expected: 3, edit, .. })
            if edit.content.as_deref().is_some_and(|c| c.ends_with('!'))),
        "{sent:?}"
    );
    // Nothing on screen changes until the daemon has answered.
    assert!(!screen(&app, 100, 30)?.contains("SQLite]0;x!"));

    let asked = press(&mut app, KeyCode::Char('p'));
    assert!(change(&asked).is_none(), "sharing is confirmed first");
    let shared = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        change(&shared),
        Some(Request::Revise { edit, .. }) if edit.owner == Some(None)
    ));

    // Neither pasted text nor any other key confirms forgetting.
    press(&mut app, KeyCode::Char('f'));
    assert!(change(&app.update(Msg::Paste("\ny\n".to_owned()))).is_none());
    assert!(change(&press(&mut app, KeyCode::Char('y'))).is_none());
    press(&mut app, KeyCode::Char('f'));
    assert!(screen(&app, 100, 30)?.contains("Forget this?"));
    let gone = press(&mut app, KeyCode::Enter);
    assert!(matches!(
        change(&gone),
        Some(Request::Forget { expected: 3, .. })
    ));
    Ok(())
}

#[test]
fn memory_search_and_review_stay_in_the_view() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Proposed)?;
    // Letters typed into a search are not commands, and tab does not leave the view.
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "al");
    assert!(change(&press(&mut app, KeyCode::Tab)).is_none());
    assert_eq!(app.view, View::Memory);
    let searched = press(&mut app, KeyCode::Enter);
    assert!(
        searched
            .iter()
            .any(|e| matches!(e, Effect::Memory(a) if a.query == "al"))
    );

    remembered(&mut app, MemoryStatus::Proposed)?;
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 30)?.contains("y accept"));
    let rejected = press(&mut app, KeyCode::Char('n'));
    assert!(matches!(
        change(&rejected),
        Some(Request::Review { accept: false, .. })
    ));
    // Escape steps back out: the note, then the search, then the view.
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.view, app.memory.query.as_str()), (View::Memory, ""));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.view, View::Work);
    // The composer never received any of it.
    assert_eq!(app.composer, "");
    for (width, height) in [(30, 9), (44, 18), (80, 24), (160, 50)] {
        app.show(View::Memory);
        screen(&app, width, height)?;
    }
    Ok(())
}

#[test]
fn work_shows_the_creature_of_the_agent_being_talked_to() -> TestResult {
    let mut app = app()?;
    app.agents = vec![agent("main")?, agent("sky")?];
    app.agents[1].avatar.creature = 5;
    app.pet.still = true;
    let theme = Theme::detect(app.prefs.theme, true, |name| {
        (name == "LANG").then(|| "C.UTF-8".to_owned())
    });
    let mut terminal = Terminal::new(TestBackend::new(120, 40))?;
    let mut shown = |app: &App| -> Result<_, Box<dyn std::error::Error>> {
        theme.next_frame();
        terminal.draw(|frame| draw(app, &theme, frame))?;
        let cells = terminal.backend().buffer().content.clone();
        // The upper rows hold the creature, not the composer that names the agent.
        Ok(cells[..120 * 25]
            .iter()
            .map(|c| c.symbol())
            .collect::<String>())
    };
    let ren = shown(&app)?;
    app.selected = app.agents[1].name.clone();
    assert_ne!(shown(&app)?, ren);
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
    app.update(Msg::Chats(Ok(vec![SessionView {
        id: SessionId::new(Uuid::from_u128(3)),
        agent: AgentName::main(),
        title: "old title".into(),
        tasks: 1,
        updated_at: protocol::Timestamp(0),
        current: true,
        archived: false,
        excerpt: None,
    }])));
    control(&mut app, 'e');
    press(&mut app, KeyCode::Esc);
    assert!(screen(&app, 90, 30)?.contains("old title"));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
    Ok(())
}

fn beside_a_conversation(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    app.prefs.rail = true;
    answered(app, &["done."]);
    screen(app, 140, 36)?;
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
        alone.contains("AGENTS") && !alone.contains("more in Team"),
        "{alone}"
    );

    app.agents = (0..5_000)
        .map(|n| agent(&format!("a{n}")))
        .collect::<Result<_, _>>()?;
    app.agents.push(agent("main")?);
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("more in Team"), "{shown}");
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
    let reading = |ticks| super::usage::Reading {
        ticks,
        rss_kb: 2048,
        at: now + std::time::Duration::from_secs(ticks),
    };
    for (n, ticks) in [0, 2].into_iter().enumerate() {
        app.update(Msg::Usage(Ok(super::usage::Sampled {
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
    assert!(shown.contains("daemon"), "{shown}");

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
fn a_long_running_task_keeps_only_its_latest_steps() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["working"]);
    app.conversation[0].run_status = RunState::Running;
    let run = app.conversation[0].run;
    app.runs = vec![task(0, "main", RunState::Running)?];
    for n in 0..1_000 {
        app.update(Msg::Update(
            run,
            Update::Tool {
                call: format!("read file{n}"),
                status: protocol::ToolStatus::Succeeded,
            },
        ));
    }
    let live = app.live.get(&run).ok_or("no live record")?;
    assert_eq!((live.activity.len(), live.earlier), (200, 800));
    assert_eq!(
        live.activity.back().map(String::as_str),
        Some("✓ read file999")
    );
    assert!(screen(&app, 100, 30)?.contains("file999"));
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
    let reading = super::usage::Reading {
        ticks: 1,
        rss_kb: 1,
        at: now,
    };
    app.update(Msg::Usage(Ok(super::usage::Sampled {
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
fn every_size_draws_with_many_agents_helpers_wide_text_and_the_gauge_on() -> TestResult {
    let mut app = app()?;
    app.prefs.usage = true;
    app.agents.extend(
        (0..30)
            .map(|n| agent(&format!("worker{n}")))
            .collect::<Result<Vec<_>, _>>()?,
    );
    let mut parent = task(1, "worker1", RunState::Running)?;
    parent.input = "調査 🦀 e\u{301}e\u{301} ".repeat(40);
    let mut helper = task(2, "worker2", RunState::Waiting)?;
    helper.parent = Some(parent.id);
    helper.input = "\u{1b}[31mred\u{1b}]52;c;AAAA\u{7} 😀😀😀".into();
    app.runs = vec![parent, helper];
    answered(
        &mut app,
        &["日本語の答え 🦀 with\u{200d}joiners and \u{1b}[2J escapes\n\n```rust\nlet x = 1;\n```"],
    );
    for width in (1..=170).step_by(3) {
        for height in (1..=60).step_by(3) {
            let shown = screen(&app, width, height)?;
            assert!(!shown.contains('\u{1b}'), "{width}x{height}");
        }
    }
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
fn one_tool_step_opens_without_opening_the_others() -> TestResult {
    let mut app = app()?;
    answered(&mut app, &["done."]);
    app.conversation[0].tools = vec![
        r#"read_file {"path":"first.txt"}"#.into(),
        r#"calculate {"expression":"6*7"}"#.into(),
    ];
    let shown = screen(&app, 140, 36)?;
    assert!(!shown.contains("path: first.txt"), "{shown}");

    control(&mut app, 'o');
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Enter);
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("path: first.txt"), "{shown}");
    assert!(!shown.contains("expression: 6*7"), "{shown}");

    type_text(&mut app, "hi");
    assert!(
        screen(&app, 140, 36)?.contains("> hi"),
        "typing leaves the steps"
    );
    Ok(())
}

#[test]
fn a_repair_is_shown_from_the_record_and_a_redone_helper_is_listed_once() -> TestResult {
    let mut app = app()?;
    app.agents.push(agent("mori")?);
    let mut parent = task(0, "main", RunState::Running)?;
    parent.input = "write the guide".into();
    let mut first = task(2, "sora", RunState::Completed)?;
    first.parent = Some(parent.id);
    let mut again = task(3, "sora", RunState::Running)?;
    again.parent = Some(parent.id);
    again.input = first.input.clone();
    again.created_at = protocol::Timestamp(first.created_at.0 + 1);
    app.runs = vec![parent.clone(), first, again.clone()];
    assert_eq!(super::sidebar::helpers(&app, parent.id), [&again]);

    answered(&mut app, &["working"]);
    app.conversation[0].run = parent.id;
    let step = |label: &str, action| protocol::RepairStep {
        kind: "helper".into(),
        label: label.into(),
        action,
    };
    let report = protocol::RunReport {
        run: parent,
        attempts: 1,
        recoveries: 0,
        steps: Vec::new(),
        children: vec![again],
        approvals: Vec::new(),
        redone: 1,
        reason: Some("a file it read has changed".into()),
        repairs: vec![protocol::RepairView {
            generation: 1,
            reason: "a file it read has changed".into(),
            from_start: false,
            changed: vec!["storage.txt".into()],
            kept_calls: 5,
            kept_tokens: 900,
            dropped_calls: 3,
            dropped_tokens: 400,
            steps: vec![
                step("@mori: document auth", protocol::StepAction::Kept),
                step("@sora: document storage", protocol::StepAction::Redone),
                step("@mori: document network", protocol::StepAction::Kept),
            ],
        }],
        spent: protocol::Spend::default(),
    };
    let theme = Theme::detect(app.prefs.theme, true, |_| None);
    let drawn: Vec<String> = super::execution::tree(&app, &theme, &report, 80)
        .iter()
        .map(ToString::to_string)
        .collect();
    let at = |text: &str| drawn.iter().position(|l| l.contains(text));
    let row = |text: &str| at(text).map(|at| drawn[at].clone()).unwrap_or_default();
    assert!(row("document auth").contains("kept"), "{drawn:?}");
    assert!(
        row("document storage  ").is_empty() && row("document network").contains("kept"),
        "a step kept after a redone one still says kept: {drawn:?}"
    );
    assert!(
        drawn
            .iter()
            .any(|l| l.contains("running again") && l.contains("document storage")),
        "{drawn:?}"
    );
    assert!(
        at("document auth") < at("running again") && at("running again") < at("document network"),
        "steps stay in the order they first ran: {drawn:?}"
    );
    assert!(!drawn.iter().any(|l| l.contains("boundary")), "{drawn:?}");

    app.inspected = Some(Box::new(super::inspector::Inspected {
        report: Box::new(report),
        context: None,
    }));
    let shown = screen(&app, 140, 36)?;
    assert!(shown.contains("Repairing - storage.txt changed"), "{shown}");
    assert!(shown.contains("running again"), "{shown}");
    Ok(())
}

fn drawn(
    app: &App,
    theme: &Theme,
    width: u16,
    height: u16,
) -> Result<String, Box<dyn std::error::Error>> {
    let mut terminal = Terminal::new(TestBackend::new(width, height))?;
    theme.next_frame();
    terminal.draw(|frame| draw(app, theme, frame))?;
    let buffer = terminal.backend().buffer();
    Ok(buffer
        .content
        .chunks(usize::from(width))
        .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>() + "\n")
        .collect())
}

fn unicode(app: &App) -> Theme {
    Theme::detect(app.prefs.theme, false, |name| match name {
        "LANG" => Some("C.UTF-8".to_owned()),
        "COLORTERM" => Some("truecolor".to_owned()),
        _ => None,
    })
}

fn populated() -> Result<App, Box<dyn std::error::Error>> {
    let mut app = app()?;
    app.agents.push(agent("mori")?);
    let awkward = "日本語の長いタスク e\u{301} \u{1b}[2J \u{1b}]0;x\u{7} 👩‍👩‍👧 end";
    let mut parent = task(1, "main", RunState::Running)?;
    parent.input = awkward.into();
    let mut helper = task(2, "sora", RunState::Waiting)?;
    helper.parent = Some(parent.id);
    let mut finished = task(3, "mori", RunState::Completed)?;
    finished.result = Some(format!("# {awkward}\n\n```rust\nlet a = 1;\n```"));
    app.runs = vec![parent.clone(), helper, finished];
    answered(&mut app, &[awkward]);
    app.conversation[0].run = parent.id;
    remembered(&mut app, MemoryStatus::Current)?;
    Ok(app)
}

#[test]
fn every_screen_fits_every_size_with_awkward_text() -> TestResult {
    let mut app = populated()?;
    let plain = Theme::detect(app.prefs.theme, true, |_| None);
    let fancy = unicode(&app);
    let sizes = [
        (1, 1),
        (20, 6),
        (40, 12),
        (76, 24),
        (112, 36),
        (160, 44),
        (250, 66),
    ];
    let check = |app: &App| -> TestResult {
        for theme in [&plain, &fancy] {
            for (width, height) in sizes {
                let shown = drawn(app, theme, width, height)?;
                assert!(!shown.contains('\u{1b}'), "{width}x{height}\n{shown}");
            }
        }
        Ok(())
    };
    for view in [View::Work, View::Memory, View::Team, View::Runs] {
        app.show(view);
        check(&app)?;
    }
    let finished = app.runs[2].clone();
    app.show(View::Runs);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
    app.update(Msg::Opened(Ok(report(finished))));
    assert!(matches!(app.overlay, Some(Overlay::Task(_))));
    check(&app)?;
    for overlay in [
        Overlay::Help,
        Overlay::Question(protocol::OperationId::new(Uuid::nil())),
        Overlay::Settings { index: 0 },
        Overlay::History {
            query: String::new(),
            index: 1,
        },
        Overlay::Inbox { index: 0 },
    ] {
        app.overlay = Some(overlay);
        check(&app)?;
    }
    app.overlay = None;
    app.runs.clear();
    app.conversation.clear();
    for view in [View::Work, View::Memory, View::Team, View::Runs] {
        app.show(view);
        check(&app)?;
    }
    Ok(())
}

#[test]
fn four_tabs_cycle_and_keep_drafts_and_selections() -> TestResult {
    let mut app = populated()?;
    type_text(&mut app, "half a thought");
    for expected in [View::Memory, View::Team, View::Runs, View::Work] {
        press(&mut app, KeyCode::Tab);
        assert_eq!(app.view, expected);
    }
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.view, View::Runs);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.view, View::Team);
    press(&mut app, KeyCode::Right);
    for (width, height) in [(40, 12), (250, 66)] {
        screen(&app, width, height)?;
    }
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.run_index, 1);
    press(&mut app, KeyCode::BackTab);
    assert_eq!(app.team_index, 1);
    app.show(View::Work);
    assert_eq!(app.composer, "half a thought");
    Ok(())
}

#[test]
fn runs_lists_by_state_previews_the_chosen_task_and_follows_ctrl_l() -> TestResult {
    let mut app = populated()?;
    let effects = control(&mut app, 'l');
    assert_eq!(app.view, View::Runs);
    let shown_run = app.conversation[0].run;
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, Effect::Open(run) if *run == shown_run)),
        "{effects:?}"
    );
    app.update(Msg::Opened(Ok(report(app.runs[0].clone()))));
    assert!(matches!(&app.overlay, Some(Overlay::Task(page)) if page.report.run.id == shown_run));
    press(&mut app, KeyCode::Esc);
    assert_eq!((app.view, app.overlay.is_none()), (View::Runs, true));

    let listed = screen(&app, 140, 36)?;
    let at = |text: &str| listed.find(text);
    assert!(
        at("RUNNING") < at("FINISHED") && at("FINISHED") < at("job 3"),
        "{listed}"
    );
    press(&mut app, KeyCode::Down);
    let asked = press(&mut app, KeyCode::Down);
    let chosen = app.runs[2].id;
    assert!(
        asked
            .iter()
            .any(|e| matches!(e, Effect::Open(run) if *run == chosen)),
        "{asked:?}"
    );
    app.update(Msg::Opened(Ok(report(app.runs[2].clone()))));
    assert!(app.overlay.is_none(), "a preview takes no focus");
    let preview = screen(&app, 140, 36)?;
    assert!(preview.contains("enter opens this task"), "{preview}");
    assert!(press(&mut app, KeyCode::Char('s')).is_empty(), "finished");
    press(&mut app, KeyCode::Char('/'));
    assert!(matches!(app.overlay, Some(Overlay::History { .. })));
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
    assert_eq!(app.composer, super::welcome::STARTERS[0].0);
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
        let art = theme.portrait(one.avatar, app.mood(one), None, None, None, false);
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
fn memory_keeps_three_views_and_says_when_counts_are_capped() -> TestResult {
    let mut app = app()?;
    app.show(View::Memory);
    remembered(&mut app, MemoryStatus::Current)?;
    let list = screen(&app, 120, 40)?;
    assert!(list.contains("all 1 "), "{list}");
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    let connected = screen(&app, 120, 40)?;
    assert!(
        connected.contains("CAME FROM") && connected.contains("GIVEN TO"),
        "{connected}"
    );
    if let Some(loaded) = &mut app.memory.loaded {
        let note = loaded.notes[0].clone();
        loaded.notes = vec![note; super::memory_view::LIMIT];
    }
    let full = screen(&app, 120, 40)?;
    assert!(full.contains("all 100+"), "{full}");
    Ok(())
}

#[test]
fn stillness_and_low_memory_stop_sampling_and_an_unchanged_reading_is_not_redrawn() -> TestResult {
    let mut app = populated()?;
    app.prefs.rail = true;
    screen(&app, 140, 36)?;
    assert!(app.pulsing());
    app.pet.still = true;
    assert!(!app.pulsing());
    app.pet.still = false;
    app.pet.strained = true;
    assert!(!app.pulsing() && app.sample_usage().is_none());
    app.pet.strained = false;
    assert!(app.sample_usage().is_some());

    let now = std::time::Instant::now();
    let sample = |seconds| {
        Msg::Usage(Ok(super::usage::Sampled {
            pid: 9,
            tui: super::usage::Reading {
                ticks: 0,
                rss_kb: 2048,
                at: now + std::time::Duration::from_secs(seconds),
            },
            daemon: None,
        }))
    };
    app.update(sample(0));
    assert!(!app.quiet, "the first numbers are new");
    let mut settled = false;
    for n in 1..80 {
        app.update(sample(n * 2));
        settled |= app.quiet;
    }
    assert!(settled, "a flat reading changes nothing on screen");
    Ok(())
}

fn said(run: RunId, report: Option<protocol::ReportView>) -> MessageView {
    MessageView {
        run,
        run_status: RunState::Completed,
        role: Role::Assistant,
        content: "@sora reported:\nthe tables are runs and tasks".into(),
        report,
        tools: Vec::new(),
    }
}

#[test]
fn enter_alone_never_answers_a_permission_question() -> TestResult {
    let mut app = app()?;
    let run = RunId::new(Uuid::from_u128(1));
    app.conversation = vec![said(run, None)];
    app.attention.apply(Some(protocol::ActivityView {
        cursor: protocol::EventCursor::START,
        items: Vec::new(),
        approvals: vec![protocol::ApprovalView {
            operation: protocol::OperationId::new(Uuid::from_u128(2)),
            run,
            agent: AgentName::main(),
            tool: "delegate".into(),
            arguments: r#"{"agent":"sora"}"#.into(),
            kind: protocol::ApprovalKind::Permission,
        }],
    }));
    assert!(screen(&app, 100, 30)?.contains("Allow once"));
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
    for expected in ["reported back", "outdated", "Talk to sora", "Inspect"] {
        assert!(shown.contains(expected), "{expected}\n{shown}");
    }
    assert!(press(&mut app, KeyCode::Enter).is_empty());
    press(&mut app, KeyCode::Right);
    press(&mut app, KeyCode::Right);
    assert!(matches!(
        press(&mut app, KeyCode::Enter).as_slice(),
        [Effect::Submit {
            request: Request::Submit { agent, .. },
            ..
        }] if agent.is_main()
    ));
    Ok(())
}

#[test]
fn the_lounge_shows_every_agent_and_opens_the_chosen_one() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Completed)?];
    app.home = true;
    let shown = screen(&app, 120, 36)?;
    for expected in ["good to see you again.", "sora", "see findings", "talk"] {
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
fn another_agent_finishing_is_announced_without_switching() -> TestResult {
    let mut app = app()?;
    app.runs = vec![task(1, "sora", RunState::Running)?];
    app.update(Msg::Snapshot(Ok(Box::new(Snapshot {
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
fn every_creature_in_the_sidebar_is_drawn_exactly_as_it_is_elsewhere() -> TestResult {
    let mut app = app()?;
    app.prefs.rail = true;
    app.pet.still = true;
    app.selected = AgentName::try_from("sora".to_owned())?;
    answered(&mut app, &["done."]);
    let theme = unicode(&app);
    let mut terminal = Terminal::new(TestBackend::new(160, 66))?;
    terminal.draw(|frame| draw(&app, &theme, frame))?;
    let buffer = terminal.backend().buffer();
    for agent in &app.agents {
        let art = if agent.name == app.selected {
            theme.figure(super::view::companion(&app), false)
        } else {
            super::lounge::portrait(&app, &theme, agent)
        };
        let pixels: Vec<_> = art
            .iter()
            .take(5)
            .enumerate()
            .flat_map(|(y, line)| {
                line.spans
                    .iter()
                    .flat_map(|span| span.content.chars().map(|c| (c, span.style)))
                    .enumerate()
                    .filter(|(_, (c, _))| "█▀▄".contains(*c))
                    .map(move |(x, (c, style))| (x as u16, y as u16, c.to_string(), style))
            })
            .collect();
        assert!(!pixels.is_empty());
        let intact = (0..40).any(|left| {
            (0..60).any(|top| {
                pixels.iter().all(|(x, y, symbol, style)| {
                    let cell = &buffer[(left + x, top + y)];
                    cell.symbol() == symbol
                        && style.fg.is_none_or(|fg| cell.fg == fg)
                        && style.bg.is_none_or(|bg| cell.bg == bg)
                })
            })
        });
        assert!(intact, "@{} was altered by the sidebar", agent.name);
    }
    for (width, height) in [(106, 10), (106, 18), (112, 24), (250, 66)] {
        screen(&app, width, height)?;
    }
    Ok(())
}

fn submitted(effects: &[Effect]) -> Option<&Request> {
    effects.iter().find_map(|e| match e {
        Effect::Submit { request, .. } => Some(request),
        _ => None,
    })
}

fn sent(request: Option<&Request>) -> Option<(&str, Option<&str>, &str)> {
    match request? {
        Request::Submit { agent, text, .. } => Some((agent.as_str(), None, text.as_str())),
        Request::Delegate {
            agent,
            helper,
            text,
            ..
        } => Some((agent.as_str(), Some(helper.as_str()), text.as_str())),
        _ => None,
    }
}

fn file_found(app: &mut App, query: &str, path: &str) {
    let found = protocol::SearchView {
        files: vec![protocol::FileHit {
            path: path.to_owned(),
            line: None,
            excerpt: String::new(),
        }],
        ..Default::default()
    };
    app.update(Msg::Found(
        query.to_owned(),
        protocol::SearchScope::FileNames,
        Ok(Box::new(found)),
    ));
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
fn a_snapshot_for_the_agent_left_behind_changes_nothing() -> TestResult {
    let mut app = app()?;
    app.update(Msg::Tick);
    type_text(&mut app, "@sora");
    press(&mut app, KeyCode::Enter);
    let late = Snapshot {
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

fn asked(app: &mut App) -> TestResult {
    app.attention.apply(Some(protocol::ActivityView {
        cursor: protocol::EventCursor(5),
        approvals: vec![protocol::ApprovalView {
            operation: protocol::OperationId::new(Uuid::from_u128(9)),
            run: RunId::new(Uuid::from_u128(1)),
            agent: AgentName::try_from("main".to_owned())?,
            tool: "delegate".into(),
            arguments: "{\"agent\":\"sora\"}".into(),
            kind: protocol::ApprovalKind::Permission,
        }],
        items: vec![],
    }));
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
fn an_answer_only_ever_applies_to_the_request_on_screen() -> TestResult {
    let mut app = app()?;
    asked(&mut app)?;
    control(&mut app, 'a');
    let replaced = protocol::ActivityView {
        cursor: protocol::EventCursor(6),
        approvals: vec![protocol::ApprovalView {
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
        agent: AgentName::main(),
        agents: app.agents.clone(),
        runs: vec![],
        conversation: Some(vec![]),
        activity: Some(replaced),
    }))));
    assert!(app.overlay.is_none());
    let effects = press(&mut app, KeyCode::Char('o'));
    assert!(!effects.iter().any(|e| matches!(e, Effect::Send(_))));
    Ok(())
}
