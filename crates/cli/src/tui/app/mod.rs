//! UI state and its transitions. No terminal or socket access happens here.

use super::objective::{Plan, Planned};
use super::theme::Theme;
use super::{
    Start,
    attention::{self, Attention},
    avatar::Mood,
    markdown,
    memory::{self, MemoryPage},
    permissions::{Ask, Permissions},
    pet::{Act, Facts, Pet},
    prefs::Prefs,
    setup::{Hidden, Setup, Step},
    tasks::{self, TaskPage},
    welcome,
};
use super::{
    chats::{self, Chats},
    composer::{Composer, Move},
    example,
    finder::{Finder, Item},
    inline::{Asked, BUSY},
    inspector::Inspected,
    intent::{self, Intent},
    motion,
    prefs::Place,
    steps::Steps,
    suggest::{Suggest, Trigger},
    usage::{self, Usage},
};
use crate::client::{ClientError, new_request_id};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use protocol::{
    ActivityView, AgentName, AgentView, ContextView, DiffView, Discovery, ErrorKind, EventCursor,
    HostedProvider, MessageView, ModelList, ModelReport, ModelSettings, OperationId, Permission,
    PermissionView, ProtocolError, PullProgress, Purpose, Request, RequestId, Role, RunId,
    RunReport, RunView, TaskText, Timestamp, ToolStatus, Update, WorkspaceView, state::AgentState,
    state::RunState,
};
use protocol::{AttachmentView, SearchScope, SearchView, SessionChange, SessionId, SessionView};
use ratatui::text::Span;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod actions;
mod keys;
mod letters;
mod lookups;
mod overlays;
mod replies;
mod sending;
mod shortcuts;
mod status;
mod types;

use actions::CANCELLING;
pub(super) use actions::{ACTIONS, shortcut};
pub(super) use shortcuts::{Shortcut, named};
use types::Pending;
pub(super) use types::{
    Anchor, Click, Effect, Field, Live, Msg, NewAgent, Overlay, Reading, Snapshot, View,
};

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
    pub attention: Attention,
    pub composer: Composer,
    pub suggest: Suggest,
    pub focus: Option<(Asked, usize)>,
    pub home: bool,
    pub tile: Option<usize>,
    pub entry: Option<usize>,
    drafts: HashMap<String, Composer>,
    pub preview: (String, Vec<AttachmentView>),
    pub inspected: Option<Box<Inspected>>,
    inspecting: Option<(RunId, RunState)>,
    searching: String,
    search_running: bool,
    pricing: bool,
    hurried: bool,
    pub cleared: Option<String>,
    back: Option<Box<Finder>>,
    under: Option<Box<TaskPage>>,
    lens_wanted: bool,
    pub wide: Cell<bool>,
    pub furthest: Cell<usize>,
    pub applying_passed: bool,
    pub live: HashMap<RunId, Live>,
    following: HashSet<RunId>,
    pub notice: Option<String>,
    pub offline: bool,
    pub reading: Reading,
    // Each agent's mood and when it was seen to change.
    moods: HashMap<String, (Mood, Option<u64>)>,
    /// The rules of the agent whose profile Team shows.
    pub profile: Option<(AgentName, Option<Vec<PermissionView>>)>,
    /// When the shown creature was last said hello to.
    pub greeted: Option<u64>,
    pub raw: bool,
    pub team_index: usize,
    pub run_index: usize,
    pub peek: Option<Box<TaskPage>>,
    peeking: Option<RunId>,
    pub starter: Option<usize>,
    pub quiet: bool,
    /// Whether Team spells out the model's endpoint.
    pub model_details: bool,
    pub memory: MemoryPage,
    /// A task the user asked to see, and whether to ask about stopping it.
    awaiting: Option<(RunId, bool)>,
    pending: Option<Pending>,
    asked: Option<AgentName>,
    pub sending: bool,
    refreshing: bool,
    /// Something changed while a refresh was in flight.
    stale: bool,
    watching: bool,
    cursor: EventCursor,
    setup_only: bool,
    pub quit: bool,
    pub pet: Pet,
    pub prefs: Prefs,
    /// Asked for by the environment; never written to the saved preferences.
    reduced_motion: bool,
    pub steps: Steps,
    pub epoch: Instant,
    /// The view the tab marker is sliding from.
    pub slid: Option<(View, Instant)>,
    /// A task that finished while watched, and when.
    pub finished: Option<(RunId, Duration, Instant)>,
    /// In the workspace without a model, by choice.
    pub exploring: bool,
    pub usage: Usage,
    pub diffs: HashMap<OperationId, Option<Box<DiffView>>>,
    pub bypass: Option<(RequestId, AgentName)>,
}

/// Rows of the settings panel that can be changed or opened.
pub(super) const SETTINGS: usize = 15;

// Counted from the task's start: runs carry no finish time.
const DONE_FOR: u64 = 600;

const COPYABLE: usize = 20;

/// Silence from the model before Ren gets drowsy.
const SLOW_AFTER: u64 = 20;

/// Seconds before a local model is reported as not keeping up.
const SILENT_TOO_LONG: u64 = 60;

const RUNNING_TOO_LONG: u64 = 180;

pub(super) const SLIDE: Duration = Duration::from_millis(120);

/// Whole seconds since the daemon recorded `then`.
pub(super) fn elapsed(then: Timestamp) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let then = Duration::from_millis(u64::try_from(then.0).unwrap_or(0));
    now.saturating_sub(then).as_secs()
}

impl App {
    pub(in crate::tui) fn at_work(&self, agent: &AgentName) -> bool {
        !self.offline
            && self.runs.iter().any(|r| {
                r.agent == *agent && matches!(r.status, RunState::Queued | RunState::Running)
            })
    }

    pub(in crate::tui) fn held(&self, run: RunId) -> bool {
        self.attention.stopped().iter().any(|held| held.run == run)
    }

    pub(in crate::tui) fn busy(&self) -> usize {
        self.agents.iter().filter(|a| self.at_work(&a.name)).count()
    }
}

pub(super) const fn unfinished(status: RunState) -> bool {
    matches!(
        status,
        RunState::Queued | RunState::Running | RunState::Waiting
    )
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
            attention: Attention::default(),
            composer: Composer::default(),
            suggest: Suggest::default(),
            focus: None,
            home: false,
            tile: None,
            entry: None,
            drafts: HashMap::new(),
            preview: (String::new(), Vec::new()),
            inspected: None,
            inspecting: None,
            searching: String::new(),
            search_running: false,
            pricing: false,
            hurried: false,
            cleared: None,
            back: None,
            under: None,
            lens_wanted: false,
            wide: Cell::new(false),
            furthest: Cell::new(0),
            applying_passed: false,
            live: HashMap::new(),
            following: HashSet::new(),
            notice: None,
            offline: false,
            reading: Reading::default(),
            moods: HashMap::new(),
            profile: None,
            greeted: None,
            raw: false,
            team_index: 0,
            run_index: 0,
            peek: None,
            peeking: None,
            starter: None,
            quiet: false,
            model_details: false,
            memory: MemoryPage::new(),
            awaiting: None,
            pending: None,
            asked: None,
            sending: false,
            refreshing: false,
            stale: false,
            watching: false,
            cursor: EventCursor::START,
            setup_only: false,
            quit: false,
            pet: Pet::new(false),
            prefs: Prefs::default(),
            reduced_motion: false,
            steps: Steps::default(),
            epoch: Instant::now(),
            slid: None,
            finished: None,
            exploring: false,
            usage: Usage::default(),
            diffs: HashMap::new(),
            bypass: None,
        };
        match start {
            Start::Work(agent) => {
                app.selected = agent.clone().unwrap_or_else(AgentName::main);
                app.asked = agent;
            }
            Start::Team => app.view = View::Team,
            Start::Memory => app.view = View::Memory,
            Start::NewAgent => app.overlay = Some(Overlay::NewAgent(NewAgent::new())),
            Start::Setup => app.onboard(),
            Start::SetupOnly => app.setup_only = true,
        }
        app
    }

    pub(super) fn opened(&mut self, workspace: WorkspaceView) {
        self.workspace = Some(workspace);
    }

    pub(super) fn onboard(&mut self) {
        self.overlay = Some(Overlay::Setup(Box::new(Setup::new())));
    }

    pub(super) fn new_folder(&mut self, known: WorkspaceView) {
        let mut setup = Setup::new();
        setup.step = Step::Folder {
            index: 0,
            known: Box::new(known),
        };
        self.overlay = Some(Overlay::Setup(Box::new(setup)));
    }

    /// Something needs a model that is not set up yet.
    fn need_model(&mut self, why: &'static str) -> Vec<Effect> {
        let mut setup = Setup::new();
        setup.why = Some(why);
        self.overlay = Some(Overlay::Setup(Box::new(setup)));
        vec![Effect::Discover { refresh: false }]
    }

    pub(super) fn initial_effects(&mut self) -> Vec<Effect> {
        let mut effects = vec![];
        if matches!(self.overlay, Some(Overlay::Setup(_))) {
            effects.push(Effect::Discover { refresh: false });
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

    pub(super) fn refresh(&mut self) -> Option<Effect> {
        if self.refreshing || self.workspace.is_none() {
            self.stale |= self.refreshing;
            return None;
        }
        self.refreshing = true;
        Some(Effect::Refresh)
    }

    /// The unfinished run of the selected agent that is executing or next.
    pub(super) fn active_run(&self) -> Option<&RunView> {
        self.current_run(&self.selected)
    }

    pub(super) fn current_run(&self, agent: &AgentName) -> Option<&RunView> {
        self.runs
            .iter()
            .rev()
            .filter(|run| run.agent == *agent && unfinished(run.status))
            .min_by_key(|run| {
                let paused = run.status != RunState::Running;
                (self.held(run.id), paused, run.waiting.is_some())
            })
    }

    fn latest(&self) -> Option<(RunId, RunState)> {
        let last = self.conversation.last().filter(|_| !self.exploring);
        last.map(|m| (m.run, m.run_status))
    }

    pub(super) fn restore(&mut self, mut place: Place) {
        let last = AgentName::try_from(place.agent).ok();
        if let Some(agent) = self.asked.take().or(last) {
            self.selected = agent;
        }
        self.drafts = place
            .drafts
            .into_iter()
            .map(|(agent, draft)| (agent, Composer::from(draft.as_str())))
            .collect();
        for agent in std::mem::take(&mut place.commands) {
            if let Some(draft) = self.drafts.get_mut(&agent) {
                draft.command = true;
            }
        }
        for (agent, helper) in std::mem::take(&mut place.helpers) {
            self.drafts.entry(agent).or_default().helper = AgentName::try_from(helper).ok();
        }
        self.composer = self
            .drafts
            .remove(self.selected.as_str())
            .unwrap_or_default();
    }

    pub(super) fn place(&self) -> Place {
        let all = self
            .drafts
            .iter()
            .map(|(agent, draft)| (agent.as_str(), draft))
            .filter(|(agent, _)| *agent != self.selected.as_str())
            .chain([(self.selected.as_str(), &self.composer)]);
        let mut place = Place {
            agent: self.selected.to_string(),
            ..Place::default()
        };
        for (agent, draft) in all {
            if !draft.is_empty() {
                place.drafts.insert(agent.to_owned(), draft.to_string());
                if draft.command {
                    place.commands.insert(agent.to_owned());
                }
            }
            if let Some(helper) = &draft.helper {
                place.helpers.insert(agent.to_owned(), helper.to_string());
            }
        }
        place
    }

    pub(super) fn open(&mut self, run: RunId, stop: bool) -> Vec<Effect> {
        self.awaiting = Some((run, stop));
        vec![Effect::Open(run)]
    }

    pub(super) fn attend(&mut self, needed: attention::Needed) -> Vec<Effect> {
        match needed {
            attention::Needed::Answer(operation) => {
                self.overlay = Some(Overlay::Question(operation, 0));
                vec![]
            }
            attention::Needed::Decide(run) | attention::Needed::Broke(run) => self.open(run, false),
            attention::Needed::Review(run) => self.review(run),
        }
    }

    pub(super) fn next_need(&mut self) -> Vec<Effect> {
        match attention::needed(self).first() {
            Some((_, needed)) => self.attend(*needed),
            None => Vec::new(),
        }
    }

    pub(super) fn question(&mut self, run: Option<RunId>) {
        let approvals = self.attention.approvals();
        let asked = approvals
            .iter()
            .find(|a| run.is_some_and(|run| a.run == run))
            .or_else(|| approvals.first());
        self.overlay = asked.map(|a| Overlay::Question(a.operation, 0));
    }

    pub(super) fn select(&mut self, agent: AgentName) -> Vec<Effect> {
        if agent != self.selected {
            self.suggest = Suggest::default();
            let draft = std::mem::take(&mut self.composer);
            self.drafts.insert(self.selected.to_string(), draft);
            self.composer = self.drafts.remove(agent.as_str()).unwrap_or_default();
            self.selected = agent;
            self.conversation.clear();
            self.steps.reset();
            self.inspected = None;
            self.reading.follow();
            self.focus = None;
            self.starter = None;
            self.notice = None;
        }
        self.view = View::Work;
        self.home = false;
        self.refresh().into_iter().collect()
    }

    fn failed(&mut self, error: &ClientError) {
        let gone = match error {
            ClientError::NotRunning | ClientError::Io(_) | ClientError::Timeout => true,
            ClientError::Protocol(error) => matches!(error, ProtocolError::Incomplete),
            ClientError::Refused(error) => error.kind == ErrorKind::ShuttingDown,
            _ => false,
        };
        if gone {
            self.offline = true;
        } else {
            self.notice = Some(error.to_string());
        }
    }

    pub(super) fn update(&mut self, message: Msg) -> Vec<Effect> {
        self.quiet = false;
        let talking = self.selected.clone();
        if let Msg::Found(_, SearchScope::Everything, _) = &message {
            self.search_running = false;
        }
        let saved = self.save_held_review(&message);
        let mut effects: Vec<Effect> = saved.into_iter().collect();
        let menu = self.lift_menu(&message);
        effects.extend(self.handle(message));
        self.lower_menu(menu);
        // A creature says hello when you turn to it.
        if self.selected != talking {
            self.greeted = self.pet.clock();
        }
        effects.extend(self.profile_effect());
        effects.extend(self.memory_effect());
        effects.extend(self.peek_effect());
        effects.extend(self.lookups());
        if self
            .bypass
            .as_ref()
            .is_some_and(|(_, agent)| *agent != self.selected)
        {
            effects.extend(self.end_bypass());
            self.notice = Some("Bypass ended because you switched agent".to_owned());
        }
        effects
    }

    fn save_held_review(&mut self, message: &Msg) -> Option<Effect> {
        let moved_on = match message {
            Msg::Key(key) => {
                let answering = matches!(key.code, KeyCode::Char('y' | 'n' | 'u'));
                let held = key.modifiers.contains(KeyModifiers::ALT);
                let control = key.modifiers.contains(KeyModifiers::CONTROL);
                let kept = match &self.overlay {
                    None => answering && held || control && key.code == KeyCode::Char('k'),
                    Some(Overlay::Palette(finder)) if key.code == KeyCode::Enter => {
                        finder.takes(self, &['y', 'n', 'u'])
                    }
                    Some(Overlay::Palette(_)) => !control,
                    Some(_) => false,
                };
                !(kept && self.view == View::Memory)
            }
            Msg::Paste(_) | Msg::Click(_) => true,
            _ => false,
        };
        let ask = moved_on.then(|| self.memory.save_held()).flatten()?;
        Some(Effect::Memory(ask))
    }

    fn follow(&mut self, run: RunId) -> Vec<Effect> {
        if self.following.insert(run) {
            vec![Effect::Follow(run)]
        } else {
            vec![]
        }
    }

    pub(super) fn load_prefs(&mut self, prefs: Prefs, reduced_motion: bool) {
        let motion = prefs.motion;
        self.prefs = prefs;
        self.reduced_motion = reduced_motion;
        self.set_motion(motion);
    }
}
