//! UI state and its transitions. No terminal or socket access happens here.

use super::{
    Start,
    pet::{Act, Facts, Pet},
    setup::Setup,
};
use crate::client::{ClientError, new_request_id};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use protocol::{
    AgentName, AgentView, ErrorKind, EventCursor, LocalServer, MessageView, ModelReport,
    ModelSettings, Purpose, Request, RequestId, RunId, RunView, TaskText, ToolStatus, Update,
    WorkspaceView, state::RunState,
};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Work,
    Memory,
    Team,
}

#[derive(Debug)]
pub(super) enum Overlay {
    AgentPicker {
        filter: String,
        index: usize,
    },
    Palette {
        input: String,
        index: usize,
    },
    Help,
    Status(Vec<String>),
    ConfirmShutdown,
    /// Recent tasks of every agent.
    History {
        index: usize,
    },
    /// One finished task with its answer.
    Task {
        run: Box<RunView>,
        scroll: u16,
    },
    NewAgent(NewAgent),
    Setup(Box<Setup>),
}

#[derive(Debug)]
pub(super) struct NewAgent {
    pub name: String,
    pub purpose: String,
    pub on_purpose: bool,
    pub error: Option<String>,
    /// Kept across retries so a lost reply cannot create a second agent.
    id: RequestId,
}

impl NewAgent {
    fn new() -> Self {
        Self {
            name: String::new(),
            purpose: String::new(),
            on_purpose: false,
            error: None,
            id: new_request_id(),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Live {
    pub draft: String,
    pub activity: Vec<String>,
    pub waiting: Option<String>,
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub agent: AgentName,
    pub agents: Vec<AgentView>,
    pub runs: Vec<RunView>,
    pub conversation: Option<Vec<MessageView>>,
}

#[derive(Debug)]
pub(super) enum Msg {
    Key(KeyEvent),
    Paste(String),
    Tick,
    Changed(Result<EventCursor, ClientError>),
    Snapshot(Result<Box<Snapshot>, ClientError>),
    Reconnected(Result<(), ClientError>),
    Resolved(Result<WorkspaceView, ClientError>),
    Submitted(Result<RunId, ClientError>),
    Created(Result<AgentView, ClientError>),
    Sent(Result<(), ClientError>),
    Update(RunId, Update),
    FollowEnded(RunId),
    Discovered(Result<Vec<LocalServer>, ClientError>),
    Probed(Result<ModelReport, ClientError>),
    Status(Vec<String>),
    Opened(Result<RunView, ClientError>),
    Stopped(Result<(), ClientError>),
}

#[derive(Debug)]
pub(super) enum Effect {
    Refresh,
    Watch(EventCursor),
    Reconnect,
    Resolve,
    Submit { id: RequestId, request: Request },
    Create { id: RequestId, request: Request },
    Follow(RunId),
    Send(Request),
    Discover,
    Probe(ModelSettings),
    Setup(ModelSettings),
    Status,
    Open(RunId),
    Shutdown,
    Suspend,
}

/// Palette actions as `(command, description)`.
pub(super) const ACTIONS: [(&str, &str); 14] = [
    ("new", "create an agent: new <name> <purpose>"),
    ("switch", "switch agent"),
    ("conversation", "start a new conversation"),
    ("cancel", "cancel the running task"),
    ("work", "open Work"),
    ("team", "open Team"),
    ("memory", "open Memory"),
    ("settings", "change the model for this workspace"),
    ("history", "recent tasks and their answers"),
    ("status", "daemon, model and this machine"),
    ("help", "keys and commands"),
    ("quiet", "stop or resume mascot motion"),
    ("detach", "leave; work keeps running"),
    ("shutdown", "stop the background daemon and leave"),
];

pub(super) fn matching_actions(input: &str) -> Vec<(&'static str, &'static str)> {
    let word = input.split_whitespace().next().unwrap_or("");
    // Names that start with the word come first, then descriptions that mention it.
    let named = ACTIONS
        .into_iter()
        .filter(|(name, _)| name.starts_with(word));
    let described = ACTIONS
        .into_iter()
        .filter(|(name, about)| !name.starts_with(word) && about.contains(word));
    named.chain(described).collect()
}

#[derive(Debug)]
pub(super) struct App {
    pub view: View,
    pub overlay: Option<Overlay>,
    pub directory: PathBuf,
    pub workspace: Option<WorkspaceView>,
    pub agents: Vec<AgentView>,
    /// Local to this client; other terminals are unaffected.
    pub selected: AgentName,
    pub runs: Vec<RunView>,
    pub conversation: Vec<MessageView>,
    pub composer: String,
    drafts: HashMap<String, String>,
    pub live: HashMap<RunId, Live>,
    following: HashSet<RunId>,
    pub notice: Option<String>,
    pub offline: bool,
    /// Lines scrolled up from the newest.
    pub scroll: u16,
    pub team_index: usize,
    /// A submission awaiting acknowledgment, and its text.
    pending: Option<(RequestId, Request, String)>,
    pub sending: bool,
    refreshing: bool,
    /// Something changed while a refresh was in flight.
    stale: bool,
    watching: bool,
    cursor: EventCursor,
    setup_only: bool,
    pub quit: bool,
    pub pet: Pet,
}

impl App {
    pub(super) fn new(start: Start, directory: PathBuf) -> Self {
        let mut app = Self {
            view: View::Work,
            overlay: None,
            directory,
            workspace: None,
            agents: Vec::new(),
            selected: AgentName::main(),
            runs: Vec::new(),
            conversation: Vec::new(),
            composer: String::new(),
            drafts: HashMap::new(),
            live: HashMap::new(),
            following: HashSet::new(),
            notice: None,
            offline: false,
            scroll: 0,
            team_index: 0,
            pending: None,
            sending: false,
            refreshing: false,
            stale: false,
            watching: false,
            cursor: EventCursor::START,
            setup_only: false,
            quit: false,
            pet: Pet::new(false),
        };
        match start {
            Start::Work(agent) => app.selected = agent.unwrap_or_else(AgentName::main),
            Start::Team => app.view = View::Team,
            Start::Memory => app.view = View::Memory,
            Start::NewAgent => app.overlay = Some(Overlay::NewAgent(NewAgent::new())),
            Start::Setup => app.onboard(),
            Start::SetupOnly => app.setup_only = true,
        }
        app
    }

    pub(super) fn pet_facts(&self) -> Facts {
        let setup = match &self.overlay {
            Some(Overlay::Setup(setup)) => Some(setup),
            _ => None,
        };
        Facts {
            lost: self.offline || setup.is_some_and(|s| s.error.is_some()),
            working: self.active_run().is_some(),
            listening: setup.is_some() || !self.composer.is_empty(),
        }
    }

    /// When the mascot next changes, if it is on screen at all.
    pub(super) fn pet_wait(&self) -> Option<Duration> {
        let shown = match &self.overlay {
            Some(Overlay::Setup(_)) => true,
            Some(_) => false,
            None => self.view == View::Work,
        };
        shown.then(|| self.pet.frame(self.pet_facts()).1).flatten()
    }

    pub(super) fn opened(&mut self, workspace: WorkspaceView) {
        self.workspace = Some(workspace);
    }

    pub(super) fn onboard(&mut self) {
        self.overlay = Some(Overlay::Setup(Box::new(Setup::new())));
    }

    pub(super) fn initial_effects(&mut self) -> Vec<Effect> {
        let mut effects = vec![];
        if matches!(self.overlay, Some(Overlay::Setup(_))) {
            effects.push(Effect::Discover);
        }
        effects.extend(self.refresh());
        effects.extend(self.watch());
        effects
    }

    /// Waits for the next change instead of polling.
    fn watch(&mut self) -> Option<Effect> {
        if self.watching || self.workspace.is_none() {
            return None;
        }
        self.watching = true;
        Some(Effect::Watch(self.cursor))
    }

    fn refresh(&mut self) -> Option<Effect> {
        if self.refreshing || self.workspace.is_none() {
            self.stale |= self.refreshing;
            return None;
        }
        self.refreshing = true;
        Some(Effect::Refresh)
    }

    /// The unfinished run of the selected agent that is executing or next.
    pub(super) fn active_run(&self) -> Option<&RunView> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.agent == self.selected && unfinished(run.status))
    }

    pub(super) fn select(&mut self, agent: AgentName) -> Vec<Effect> {
        if agent != self.selected {
            let draft = std::mem::take(&mut self.composer);
            self.drafts.insert(self.selected.to_string(), draft);
            self.composer = self.drafts.remove(agent.as_str()).unwrap_or_default();
            self.selected = agent;
            self.conversation.clear();
            self.scroll = 0;
        }
        self.view = View::Work;
        self.refresh().into_iter().collect()
    }

    fn failed(&mut self, error: &ClientError) {
        if matches!(
            error,
            ClientError::NotRunning | ClientError::Io(_) | ClientError::Timeout
        ) {
            self.offline = true;
        } else {
            self.notice = Some(error.to_string());
        }
    }

    pub(super) fn update(&mut self, message: Msg) -> Vec<Effect> {
        match message {
            Msg::Key(key) => {
                self.pet.touch();
                self.key(key)
            }
            // Pasted text is inserted literally: it never runs a command or confirms anything.
            Msg::Paste(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                match &mut self.overlay {
                    None => self.composer.push_str(&text),
                    Some(Overlay::NewAgent(form)) => {
                        let field = if form.on_purpose {
                            &mut form.purpose
                        } else {
                            &mut form.name
                        };
                        field.push_str(&text.replace('\n', " "));
                    }
                    Some(Overlay::Setup(setup)) => setup.paste(&text),
                    Some(_) => {}
                }
                vec![]
            }
            // Only ticks while offline, to notice the daemon coming back.
            Msg::Tick => self.refresh().into_iter().collect(),
            Msg::Changed(Ok(cursor)) => {
                self.watching = false;
                self.cursor = cursor;
                self.refresh().into_iter().chain(self.watch()).collect()
            }
            Msg::Changed(Err(error)) => {
                self.watching = false;
                // A restarted daemon counts from the stored history again.
                self.cursor = EventCursor::START;
                self.failed(&error);
                vec![]
            }
            Msg::Snapshot(Ok(snapshot)) => self.apply(*snapshot),
            Msg::Snapshot(Err(error)) => {
                self.refreshing = false;
                self.failed(&error);
                vec![]
            }
            Msg::Reconnected(result) => {
                match result {
                    Ok(()) => {
                        self.offline = false;
                        self.notice = Some("reconnected".to_owned());
                    }
                    Err(error) => self.notice = Some(error.to_string()),
                }
                if self.workspace.is_none() {
                    vec![Effect::Resolve]
                } else {
                    self.refresh().into_iter().chain(self.watch()).collect()
                }
            }
            Msg::Resolved(Ok(workspace)) => {
                self.workspace = Some(workspace);
                self.overlay = None;
                self.quit = self.setup_only;
                self.refresh().into_iter().chain(self.watch()).collect()
            }
            Msg::Resolved(Err(error)) => {
                match &mut self.overlay {
                    Some(Overlay::Setup(setup)) => setup.failed(error.to_string()),
                    _ => self.failed(&error),
                }
                vec![]
            }
            Msg::Submitted(result) => {
                self.sending = false;
                match result {
                    Ok(run) => {
                        // Only now is the task saved, so only now does it leave the composer.
                        if let Some((_, _, text)) = self.pending.take()
                            && self.composer == text
                        {
                            self.composer.clear();
                        }
                        self.notice = None;
                        self.scroll = 0;
                        self.pet.react(Act::Bounce);
                        let mut effects = self.follow(run);
                        effects.extend(self.refresh());
                        effects
                    }
                    Err(error) => {
                        if let ClientError::Refused(_) = error {
                            self.pending = None;
                        }
                        self.failed(&error);
                        vec![]
                    }
                }
            }
            Msg::Created(Ok(agent)) => {
                self.overlay = None;
                self.notice = Some(format!("created @{}", agent.name));
                self.select(agent.name)
            }
            Msg::Created(Err(error)) => {
                match &mut self.overlay {
                    Some(Overlay::NewAgent(form)) => {
                        form.error = Some(error.to_string());
                        if matches!(&error, ClientError::Refused(b) if b.kind == ErrorKind::DuplicateName)
                        {
                            form.on_purpose = false;
                            form.id = new_request_id();
                        }
                    }
                    _ => self.failed(&error),
                }
                vec![]
            }
            Msg::Sent(result) => {
                if let Err(error) = result {
                    self.failed(&error);
                }
                self.refresh().into_iter().collect()
            }
            Msg::Update(run, update) => self.live_update(run, update),
            Msg::FollowEnded(run) => {
                self.following.remove(&run);
                vec![]
            }
            Msg::Status(lines) => {
                // Ignored if the user already closed it.
                if let Some(Overlay::Status(shown)) = &mut self.overlay {
                    *shown = lines;
                }
                vec![]
            }
            Msg::Opened(Ok(run)) => {
                self.overlay = Some(Overlay::Task {
                    run: Box::new(run),
                    scroll: 0,
                });
                vec![]
            }
            Msg::Opened(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Stopped(Ok(())) => {
                self.quit = true;
                vec![]
            }
            Msg::Stopped(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Discovered(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    setup.discovered(result.unwrap_or_default());
                }
                vec![]
            }
            Msg::Probed(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok(report) => setup.probed(report),
                        Err(error) => setup.failed(error.to_string()),
                    }
                }
                vec![]
            }
        }
    }

    fn follow(&mut self, run: RunId) -> Vec<Effect> {
        if self.following.insert(run) {
            vec![Effect::Follow(run)]
        } else {
            vec![]
        }
    }

    fn apply(&mut self, snapshot: Snapshot) -> Vec<Effect> {
        self.refreshing = false;
        self.offline = false;
        let stale = std::mem::take(&mut self.stale);
        // A reply for a previously selected agent is stale.
        if snapshot.agent != self.selected {
            return self.refresh().into_iter().collect();
        }
        self.agents = snapshot.agents;
        self.runs = snapshot.runs;
        match snapshot.conversation {
            Some(conversation) => self.conversation = conversation,
            None => {
                self.notice = Some(format!("no agent named {}", self.selected));
                self.selected = AgentName::main();
            }
        }
        self.live.retain(|id, _| {
            self.runs
                .iter()
                .any(|r| r.id == *id && unfinished(r.status))
        });
        let active: Vec<RunId> = self
            .runs
            .iter()
            .filter(|r| r.agent == self.selected && unfinished(r.status))
            .map(|r| r.id)
            .collect();
        let mut effects: Vec<Effect> = active
            .into_iter()
            .flat_map(|run| self.follow(run))
            .collect();
        if stale {
            effects.extend(self.refresh());
        }
        effects.extend(self.watch());
        effects
    }

    fn live_update(&mut self, run: RunId, update: Update) -> Vec<Effect> {
        let live = self.live.entry(run).or_default();
        match update {
            Update::Draft { text } => live.draft.push_str(&text),
            Update::Waiting { reason } => live.waiting = reason,
            Update::DraftDiscarded { reason } => {
                live.draft.clear();
                live.activity.push(format!("retrying: {reason}"));
            }
            Update::Tool { call, status } => {
                live.draft.clear();
                match status {
                    ToolStatus::Started => {
                        if ["read", "list", "search"]
                            .iter()
                            .any(|t| call.starts_with(t))
                        {
                            self.pet.react(Act::Curious);
                        }
                    }
                    ToolStatus::Succeeded => live.activity.push(format!("✓ {call}")),
                    ToolStatus::Failed => live.activity.push(format!("✗ {call}")),
                }
            }
            Update::Finished { run: finished } => {
                match finished.status {
                    RunState::Completed => self.pet.react(Act::Happy),
                    RunState::Failed => self.pet.react(Act::Confused),
                    RunState::Queued
                    | RunState::Running
                    | RunState::Waiting
                    | RunState::Cancelled => {}
                }
                self.live.remove(&run);
                return self.refresh().into_iter().collect();
            }
        }
        vec![]
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Char('z') if control => return vec![Effect::Suspend],
            KeyCode::Char('r') if control && self.offline => return vec![Effect::Reconnect],
            _ => {}
        }
        if let Some(overlay) = self.overlay.take() {
            return self.overlay_key(overlay, key);
        }
        match key.code {
            KeyCode::Char('c') if control => return self.interrupt(),
            KeyCode::Char('d') if control && self.composer.is_empty() => self.quit = true,
            KeyCode::Char('k') if control => {
                self.overlay = Some(Overlay::Palette {
                    input: String::new(),
                    index: 0,
                });
            }
            KeyCode::Tab => self.cycle(1),
            KeyCode::BackTab => self.cycle(2),
            KeyCode::Esc => {
                self.notice = None;
                self.view = View::Work;
            }
            KeyCode::PageUp => self.scroll = self.scroll.saturating_add(8),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_sub(8),
            code => {
                return match self.view {
                    View::Work => self.compose(code, key.modifiers),
                    View::Team => self.team(code),
                    View::Memory => {
                        if code == KeyCode::Char('?') {
                            self.overlay = Some(Overlay::Help);
                        }
                        vec![]
                    }
                };
            }
        }
        vec![]
    }

    fn cycle(&mut self, steps: usize) {
        let views = [View::Work, View::Memory, View::Team];
        let current = views.iter().position(|v| *v == self.view).unwrap_or(0);
        self.view = views[(current + steps) % views.len()];
        self.notice = None;
    }

    /// Ctrl+C cancels the visible task, or clears the composer. It never stops other work.
    fn interrupt(&mut self) -> Vec<Effect> {
        if let Some(run) = self.active_run().map(|r| r.id) {
            self.notice = Some("cancelling…".to_owned());
            return vec![Effect::Send(Request::Cancel { run })];
        }
        if self.composer.is_empty() {
            self.notice = Some("ctrl+d detaches".to_owned());
        }
        self.composer.clear();
        vec![]
    }

    fn compose(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
        match code {
            KeyCode::Char('@') if self.composer.is_empty() => {
                self.overlay = Some(Overlay::AgentPicker {
                    filter: String::new(),
                    index: 0,
                });
            }
            KeyCode::Char('/') if self.composer.is_empty() => {
                self.overlay = Some(Overlay::Palette {
                    input: String::new(),
                    index: 0,
                });
            }
            KeyCode::Char('?') if self.composer.is_empty() => self.overlay = Some(Overlay::Help),
            KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) => self.composer.push(c),
            KeyCode::Backspace => {
                self.composer.pop();
            }
            KeyCode::Enter if modifiers.contains(KeyModifiers::ALT) => self.composer.push('\n'),
            KeyCode::Enter => return self.submit(),
            KeyCode::Up => self.scroll = self.scroll.saturating_add(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_sub(1),
            _ => {}
        }
        vec![]
    }

    fn submit(&mut self) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        if self.sending || self.composer.trim().is_empty() {
            return vec![];
        }
        // `\@` and `\/` send a literal first character.
        let literal = self
            .composer
            .strip_prefix('\\')
            .filter(|rest| rest.starts_with(['@', '/', '?']))
            .unwrap_or(&self.composer);
        let text = match TaskText::try_from(literal.to_owned()) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(error.to_owned());
                return vec![];
            }
        };
        let request = Request::Submit {
            workspace,
            agent: self.selected.clone(),
            text,
        };
        // Retrying an unacknowledged task reuses its id, so it cannot run twice.
        let id = match &self.pending {
            Some((id, previous, _)) if *previous == request => *id,
            _ => new_request_id(),
        };
        self.pending = Some((id, request.clone(), self.composer.clone()));
        self.sending = true;
        vec![Effect::Submit { id, request }]
    }

    fn team(&mut self, code: KeyCode) -> Vec<Effect> {
        // The row after the last agent is "+ new".
        match code {
            KeyCode::Up => self.team_index = self.team_index.saturating_sub(1),
            KeyCode::Down => self.team_index = (self.team_index + 1).min(self.agents.len()),
            KeyCode::Enter => match self.agents.get(self.team_index) {
                Some(agent) => return self.select(agent.name.clone()),
                None => self.overlay = Some(Overlay::NewAgent(NewAgent::new())),
            },
            KeyCode::Char('+') => self.overlay = Some(Overlay::NewAgent(NewAgent::new())),
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help),
            _ => {}
        }
        vec![]
    }

    pub(super) fn picker_matches(&self, filter: &str) -> Vec<&AgentView> {
        let filter = filter.to_ascii_lowercase();
        self.agents
            .iter()
            .filter(|agent| {
                // Subsequence match: "sr" finds "sora".
                let mut letters = agent.name.as_str().chars().map(|c| c.to_ascii_lowercase());
                filter.chars().all(|wanted| letters.any(|c| c == wanted))
            })
            .collect()
    }

    /// Handles a key while an overlay is open; the overlay is restored unless it closes.
    fn overlay_key(&mut self, overlay: Overlay, key: KeyEvent) -> Vec<Effect> {
        let cancel = key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL));
        match overlay {
            Overlay::Setup(mut setup) => {
                if cancel && !setup.back() {
                    // Without a workspace there is nothing to go back to.
                    self.quit = self.workspace.is_none() || self.setup_only;
                    return vec![];
                }
                let effects = if cancel { vec![] } else { setup.key(key.code) };
                self.overlay = Some(Overlay::Setup(setup));
                effects
            }
            _ if cancel => vec![],
            Overlay::Help | Overlay::Status(_) => vec![],
            Overlay::ConfirmShutdown => {
                if key.code == KeyCode::Enter {
                    self.notice = Some("stopping…".to_owned());
                    return vec![Effect::Shutdown];
                }
                self.overlay = Some(Overlay::ConfirmShutdown);
                vec![]
            }
            Overlay::History { mut index } => {
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(self.runs.len().saturating_sub(1)),
                    KeyCode::Enter => {
                        return match self.runs.get(index) {
                            // Unfinished work is watched live in its agent's conversation.
                            Some(run) if unfinished(run.status) => self.select(run.agent.clone()),
                            Some(run) => vec![Effect::Open(run.id)],
                            None => vec![],
                        };
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::History { index });
                vec![]
            }
            Overlay::Task { run, mut scroll } => {
                match key.code {
                    KeyCode::Up => scroll = scroll.saturating_sub(1),
                    KeyCode::Down => scroll = scroll.saturating_add(1),
                    KeyCode::PageUp => scroll = scroll.saturating_sub(8),
                    KeyCode::PageDown => scroll = scroll.saturating_add(8),
                    _ => {}
                }
                self.overlay = Some(Overlay::Task { run, scroll });
                vec![]
            }
            Overlay::AgentPicker {
                mut filter,
                mut index,
            } => {
                let matches = self.picker_matches(&filter);
                match key.code {
                    KeyCode::Enter | KeyCode::Tab => {
                        return match matches.get(index).map(|a| a.name.clone()) {
                            Some(agent) => self.select(agent),
                            None => vec![],
                        };
                    }
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(matches.len().saturating_sub(1)),
                    KeyCode::Char(c) => {
                        filter.push(c);
                        index = 0;
                    }
                    KeyCode::Backspace => {
                        if filter.pop().is_none() {
                            return vec![];
                        }
                        index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::AgentPicker { filter, index });
                vec![]
            }
            Overlay::Palette {
                mut input,
                mut index,
            } => {
                let matches = matching_actions(&input);
                match key.code {
                    KeyCode::Enter => {
                        return match matches.get(index) {
                            Some((action, _)) => self.act(action, &input),
                            None => vec![],
                        };
                    }
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(matches.len().saturating_sub(1)),
                    KeyCode::Char(c) => {
                        input.push(c);
                        index = 0;
                    }
                    KeyCode::Backspace => {
                        if input.pop().is_none() {
                            return vec![];
                        }
                        index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Palette { input, index });
                vec![]
            }
            Overlay::NewAgent(mut form) => {
                let field = if form.on_purpose {
                    &mut form.purpose
                } else {
                    &mut form.name
                };
                let mut effects = vec![];
                match key.code {
                    KeyCode::Char(c) => field.push(c),
                    KeyCode::Backspace => {
                        field.pop();
                    }
                    KeyCode::Tab | KeyCode::BackTab | KeyCode::Up | KeyCode::Down => {
                        form.on_purpose = !form.on_purpose;
                    }
                    KeyCode::Enter if !form.on_purpose => form.on_purpose = true,
                    KeyCode::Enter => effects = self.create(&mut form),
                    _ => {}
                }
                self.overlay = Some(Overlay::NewAgent(form));
                effects
            }
        }
    }

    fn create(&mut self, form: &mut NewAgent) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        let parsed = AgentName::try_from(form.name.clone())
            .and_then(|name| Ok((name, Purpose::try_from(form.purpose.clone())?)));
        match parsed {
            Ok((name, purpose)) => {
                form.error = None;
                let request = Request::CreateAgent {
                    workspace,
                    name,
                    purpose,
                };
                vec![Effect::Create {
                    id: form.id,
                    request,
                }]
            }
            Err(error) => {
                form.error = Some(error.to_owned());
                vec![]
            }
        }
    }

    fn act(&mut self, action: &str, input: &str) -> Vec<Effect> {
        let mut arguments = input.split_whitespace().skip(1);
        match action {
            "new" => {
                let mut form = NewAgent::new();
                form.name = arguments.next().unwrap_or_default().to_owned();
                form.purpose = arguments.collect::<Vec<_>>().join(" ");
                form.on_purpose = !form.name.is_empty();
                self.overlay = Some(Overlay::NewAgent(form));
            }
            "switch" => {
                self.overlay = Some(Overlay::AgentPicker {
                    filter: arguments.next().unwrap_or_default().to_owned(),
                    index: 0,
                });
            }
            "conversation" => {
                if let Some(workspace) = self.workspace.as_ref().map(|w| w.id) {
                    self.view = View::Work;
                    self.conversation.clear();
                    return vec![Effect::Send(Request::NewSession {
                        workspace,
                        agent: self.selected.clone(),
                    })];
                }
            }
            "cancel" => return self.interrupt(),
            "work" => self.view = View::Work,
            "team" => self.view = View::Team,
            "memory" => self.view = View::Memory,
            "settings" => {
                self.onboard();
                return vec![Effect::Discover];
            }
            "history" => self.overlay = Some(Overlay::History { index: 0 }),
            "status" => {
                self.overlay = Some(Overlay::Status(vec!["checking…".to_owned()]));
                return vec![Effect::Status];
            }
            "help" => self.overlay = Some(Overlay::Help),
            "quiet" => {
                self.pet.still = !self.pet.still;
                let state = if self.pet.still { "off" } else { "on" };
                self.notice = Some(format!("mascot motion {state}"));
            }
            "detach" => self.quit = true,
            "shutdown" => self.overlay = Some(Overlay::ConfirmShutdown),
            _ => {}
        }
        vec![]
    }
}

pub(super) const fn unfinished(status: RunState) -> bool {
    matches!(
        status,
        RunState::Queued | RunState::Running | RunState::Waiting
    )
}
