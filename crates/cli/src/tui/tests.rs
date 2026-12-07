//! Deterministic keyboard flows and rendering against a test backend.

use super::{
    Start,
    app::{App, Effect, Msg, Overlay, Snapshot, View},
    theme::Theme,
    view::draw,
};
use crate::client::ClientError;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use protocol::{
    AgentId, AgentName, AgentView, LocalModel, LocalServer, MessageView, ModelSettings, Request,
    Role, RunId, ServerKind, Update, WorkspaceId, WorkspaceView, state::AgentState,
    state::RunState,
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
    let theme = Theme::detect(true, |_| None);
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
    press(&mut app, KeyCode::Char('@'));
    press(&mut app, KeyCode::Enter);
    assert_eq!(app.composer, "for main");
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
        }],
        conversation: Some(vec![MessageView {
            run,
            run_status: RunState::Running,
            role: Role::User,
            content: "evil \u{1b}[2J text".into(),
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
    assert!(screen(&app, 80, 24)?.contains("not available yet"));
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
    };
    app.runs = vec![finished.clone()];
    press(&mut app, KeyCode::Char('/'));
    type_text(&mut app, "history");
    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 80, 24)?.contains("old question"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Open(id)] if *id == finished.id));
    app.update(Msg::Opened(Ok(protocol::RunView {
        result: Some("old answer".into()),
        ..finished
    })));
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

fn found(note: Option<&str>) -> Vec<LocalServer> {
    vec![LocalServer {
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
    }]
}

#[test]
fn onboarding_is_its_own_screen_with_one_step_per_choice() -> TestResult {
    let mut app = App::new(Start::Work(None), "/work".into());
    app.onboard();
    app.update(Msg::Discovered(Ok(found(Some("may be too large")))));
    let first = screen(&app, 90, 30)?;
    for expected in [
        "On this machine",
        "Connect a provider",
        "Custom endpoint",
        "Ollama detected",
    ] {
        assert!(first.contains(expected), "{expected}\n{first}");
    }
    assert!(first.contains("may be too large"));
    // Nothing of the workspace shows behind it.
    assert!(!first.contains("memory") && !first.contains("read-only"));

    press(&mut app, KeyCode::Enter);
    assert!(screen(&app, 90, 30)?.contains("which local model?"));
    let effects = press(&mut app, KeyCode::Enter);
    assert!(matches!(effects.as_slice(), [Effect::Probe(_)]));
    app.update(Msg::Probed(Err(ClientError::Timeout)));
    assert!(screen(&app, 90, 30)?.contains("which local model?"));

    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Enter);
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
        for expected in ["ren.", "@main", "give your"] {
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
        small.contains("Custom endpoint") && small.contains("enter"),
        "{small}"
    );
    Ok(())
}

/// `cargo test --release -p cli redraw_cost -- --ignored --nocapture`
#[test]
#[ignore = "benchmark"]
fn redraw_cost() -> TestResult {
    let mut app = app()?;
    // As much conversation as the daemon will ever send.
    app.conversation = (0..50)
        .map(|n| MessageView {
            run: RunId::new(Uuid::from_u128(n)),
            run_status: RunState::Completed,
            role: Role::Assistant,
            content: "a line of an answer\n".repeat(380),
            tools: Vec::new(),
        })
        .collect();
    let start = std::time::Instant::now();
    for _ in 0..20 {
        screen(&app, 120, 40)?;
    }
    let each = start.elapsed() / 20;
    println!("redraw with a full conversation  {each:?}");
    assert!(each < std::time::Duration::from_millis(50));
    Ok(())
}
