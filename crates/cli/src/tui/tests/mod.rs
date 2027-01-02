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

mod changes;
mod composer;
mod creatures;
mod layout;
mod leftovers;
mod letters;
mod memory;
mod mouse;
mod permissions;
mod picker;
mod plain;
mod receipt;
mod setup;
mod shortcuts;
mod switching;
mod tasks;
mod team;
mod words;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn agent(name: &str) -> Result<AgentView, &'static str> {
    Ok(AgentView {
        edits: protocol::Permission::Ask,
        bypassed: false,
        price: protocol::Price::Unknown,
        model: None,
        id: AgentId::new(Uuid::nil()),
        name: AgentName::try_from(name.to_owned())?,
        purpose: "General assistant.".into(),
        status: AgentState::Ready,
        avatar: protocol::Avatar::default(),
        version: 1,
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
        price: Price::Unknown,
        test: None,
        also: Vec::new(),
        search: None,
    });
    app.agents = vec![agent("main")?, agent("sora")?];
    app.prefs.everything = true;
    Ok(app)
}

fn press(app: &mut App, code: KeyCode) -> Vec<Effect> {
    app.update(Msg::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn alt(app: &mut App, c: char) -> Vec<Effect> {
    app.update(Msg::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::ALT)))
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

fn report(run: protocol::RunView) -> Box<protocol::RunReport> {
    Box::new(protocol::RunReport {
        incomplete: None,
        diffs: Vec::new(),
        test_output: None,
        edits: Vec::new(),
        kept: None,
        redone: 0,
        reason: None,
        repairs: Vec::new(),
        failures: Vec::new(),
        spent: protocol::Spend::default(),
        objective: None,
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
        left_out: Vec::new(),
        unshown: false,
        missing: Vec::new(),
        cut: false,
        check: None,
        id: RunId::new(Uuid::from_u128(n)),
        agent: AgentName::try_from(agent.to_owned())?,
        input: format!("job {n}"),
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
        outdated: false,
        kept: None,
    })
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
            failed: Vec::new(),
            unfinished: Vec::new(),
            incomplete: false,
        })
        .collect();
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
        stale: false,
    };
    let loaded = Loaded {
        left: None,
        graph: None,
        query: app.memory.query.clone(),
        notes: vec![note.clone()],
        changes: Vec::new(),
        learning: LearningView {
            mode: protocol::LearningMode::On,
            hosted: false,
            daily_limit: 0,
            used_today: 0,
            last_dream: None,
            dream_suggestions: 0,
            dream_tokens: 0,
            dreaming: false,
            review_first: false,
            enabled: true,
            pending: 1,
            agents: Vec::new(),
            last_error: None,
            connection_proposals: 0,
            last_usage: None,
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

fn beside_a_conversation(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    app.prefs.rail = true;
    answered(app, &["done."]);
    screen(app, 140, 36)?;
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

fn said(run: RunId, report: Option<protocol::ReportView>) -> MessageView {
    MessageView {
        run,
        run_status: RunState::Completed,
        role: Role::Assistant,
        content: "@sora reported:\nthe tables are runs and tasks".into(),
        report,
        tools: Vec::new(),
        failed: Vec::new(),
        unfinished: Vec::new(),
        incomplete: false,
    }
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

fn asked(app: &mut App) -> TestResult {
    app.attention.apply(Some(protocol::ActivityView {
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
