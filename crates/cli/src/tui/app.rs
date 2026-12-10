//! UI state and its transitions. No terminal or socket access happens here.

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
    setup::{Hidden, Setup},
    tasks::{self, TaskPage},
    welcome,
};
use super::{
    chats::{self, Chats},
    composer::{Composer, Move},
    finder::{Finder, Item},
    inline::Asked,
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
    ActivityView, AgentName, AgentView, ContextView, Discovery, ErrorKind, EventCursor,
    HostedProvider, MessageView, ModelList, ModelReport, ModelSettings, OperationId, Permission,
    PermissionView, PullProgress, Purpose, Request, RequestId, Role, RunId, RunReport, RunView,
    TaskText, Timestamp, ToolStatus, Update, WorkspaceView, state::AgentState, state::RunState,
};
use protocol::{AttachmentView, SearchScope, SearchView, SessionChange, SessionId, SessionView};
use ratatui::text::Span;
use std::{
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum View {
    Work,
    Memory,
    Team,
    Runs,
}

#[derive(Debug)]
pub(super) enum Overlay {
    AgentPicker {
        filter: String,
        index: usize,
    },
    Palette(Box<Finder>),
    Chats(Chats),
    Help,
    Status(Vec<String>),
    Settings {
        index: usize,
    },
    ConfirmShutdown,
    /// The oldest open question.
    Question(OperationId),
    Inbox {
        index: usize,
    },
    /// Latest tasks of every agent, narrowed by what is typed.
    History {
        query: String,
        index: usize,
    },
    Task(TaskPage),
    Permissions(Permissions),
    Copy {
        index: usize,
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

#[derive(Debug)]
struct Pending {
    id: RequestId,
    request: Request,
    from: AgentName,
    draft: String,
}

#[derive(Debug, Default)]
pub(super) struct Live {
    /// Whether the model has sent anything yet.
    pub answered: bool,
    pub draft: String,
    pub activity: VecDeque<String>,
    pub earlier: usize,
    pub waiting: Option<String>,
}

const ACTIVITY_KEPT: usize = 200;

impl Live {
    fn note(&mut self, text: String) {
        if self.activity.len() >= ACTIVITY_KEPT {
            self.activity.pop_front();
            self.earlier += 1;
        }
        self.activity.push_back(text);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Anchor {
    pub run: RunId,
    pub nth: usize,
    pub line: usize,
    pub height: usize,
    pub width: u16,
}

/// No anchor means following the newest line; only the view, which knows the lines, sets one.
#[derive(Debug, Default)]
pub(super) struct Reading {
    pub anchor: Cell<Option<Anchor>>,
    /// Lines still to move, positive upwards.
    pub pending: Cell<isize>,
}

impl Reading {
    pub(super) fn scroll(&self, up: isize) {
        self.pending.set(self.pending.get().saturating_add(up));
    }

    pub(super) fn follow(&self) {
        self.anchor.set(None);
        self.pending.set(0);
    }
}

#[derive(Debug)]
pub(super) struct Snapshot {
    pub agent: AgentName,
    pub agents: Vec<AgentView>,
    pub runs: Vec<RunView>,
    pub conversation: Option<Vec<MessageView>>,
    pub activity: Option<ActivityView>,
}

#[derive(Debug)]
pub(super) enum Msg {
    Found(String, SearchScope, Result<Box<SearchView>, ClientError>),
    Chats(Result<Vec<SessionView>, ClientError>),
    Previewed(String, Result<Vec<AttachmentView>, ClientError>),
    Inspected(Result<Box<Inspected>, ClientError>),
    Edited(Result<String, String>),
    Listed(Result<(HostedProvider, ModelList), ClientError>),
    Key(KeyEvent),
    Paste(String),
    Greet,
    Tick,
    Usage(Result<usage::Sampled, ClientError>),
    Changed(Result<EventCursor, ClientError>),
    Snapshot(Result<Box<Snapshot>, ClientError>),
    Reconnected(Result<(), ClientError>),
    Resolved(Result<WorkspaceView, ClientError>),
    Submitted(Result<RunId, ClientError>),
    Created(Result<AgentView, ClientError>),
    Sent(Result<(), ClientError>),
    Update(RunId, Update),
    FollowEnded(RunId),
    Discovered(Result<Discovery, ClientError>),
    Progress(PullProgress),
    Pulled(Result<(), ClientError>),
    Probed(Result<ModelReport, ClientError>),
    Status(Vec<String>),
    Opened(Result<Box<RunReport>, ClientError>),
    Context(Result<Box<ContextView>, ClientError>),
    Memory(Result<Box<memory::Loaded>, ClientError>),
    Permissions(AgentName, Result<Vec<PermissionView>, ClientError>),
    Stopped(Result<(), ClientError>),
}

#[derive(Debug)]
pub(super) enum Effect {
    Usage(Option<u32>),
    Search {
        query: String,
        scope: SearchScope,
    },
    Chats {
        query: String,
        archived: bool,
        change: Option<(SessionId, SessionChange)>,
    },
    Preview(String),
    Inspect(RunId),
    Edit(String),
    Refresh,
    Watch(EventCursor),
    Reconnect,
    Resolve,
    Submit {
        id: RequestId,
        request: Request,
    },
    Create {
        id: RequestId,
        request: Request,
    },
    Follow(RunId),
    Send(Request),
    /// Saves a typed key, then lists the provider's models.
    Connect {
        provider: usize,
        key: Hidden,
        refresh: bool,
    },
    Discover {
        refresh: bool,
    },
    Pull(String),
    CancelPull,
    /// Leave setup for another day.
    Later,
    SavePrefs,
    Copy(String),
    Probe(ModelSettings),
    Setup(ModelSettings),
    Status,
    Open(RunId),
    Context(RunId, Option<u32>),
    Memory(Box<memory::Ask>),
    Permissions {
        agent: AgentName,
        change: Option<(String, Permission)>,
    },
    Shutdown,
    Suspend,
}

/// Palette actions as `(command, description)`.
const CANCELLING: &str = "cancelling…";

pub(super) const ACTIONS: [(&str, &str); 31] = [
    ("inspect", "what the latest task did"),
    ("home", "the lounge: all your agents"),
    ("new", "create an agent: new <name> <purpose>"),
    ("ask", "give another agent part of your task"),
    ("switch", "switch agent"),
    ("conversation", "start a new conversation"),
    (
        "sessions",
        "previous conversations: resume, rename, archive",
    ),
    ("context", "what the latest task was given"),
    ("agents", "open or collapse the sidebar"),
    ("usage", "cpu and memory of Ren and its daemon"),
    ("attach", "add a workspace file to your message"),
    ("editor", "write your message in your editor"),
    ("cancel", "stop the running task"),
    ("work", "open Work"),
    ("team", "open Team"),
    (
        "runs",
        "open Runs: what each task did and what was repaired",
    ),
    ("memory", "open Memory"),
    ("settings", "theme, mascot, keys, provider and privacy"),
    ("model", "change the model for this workspace"),
    ("history", "search tasks: inspect, resume or stop"),
    ("resume", "unfinished tasks: watch or stop"),
    ("permissions", "what each agent may do"),
    ("approvals", "answer what agents are asking"),
    ("inbox", "what happened while you were away"),
    ("status", "daemon, model and this machine"),
    ("help", "keys and commands"),
    ("quiet", "stop or resume mascot motion"),
    ("copy", "copy an answer or a code block"),
    ("raw", "show answers as written or rendered"),
    ("detach", "leave; work keeps running"),
    ("shutdown", "stop the background daemon and leave"),
];

/// The key that does the same as an action.
pub(super) fn shortcut(action: &str) -> &'static str {
    match action {
        "cancel" => "ctrl+c",
        "approvals" => "ctrl+a",
        "detach" => "ctrl+d",
        "help" => "?",
        "copy" => "ctrl+y",
        "raw" => "ctrl+r",
        "agents" => "ctrl+t",
        "runs" => "ctrl+l",
        "editor" => "ctrl+e",
        "attach" => "@",
        _ => "",
    }
}

fn aliases(action: &str) -> &'static str {
    match action {
        "new" => "add agent create",
        "switch" => "talk agent",
        "ask" => "delegate help helper invite",
        "home" => "lounge welcome agents overview",
        "inspect" => "steps tools helpers repair details",
        "conversation" => "new chat session thread clear",
        "sessions" => "chats threads history find previous resume rename archive",
        "context" => "tokens lens what it saw inputs memory files",
        "agents" => "team sidebar list helpers tree rail",
        "usage" => "resources gauge cpu memory ram load",
        "attach" => "file reference include",
        "editor" => "long prompt compose vim",
        "cancel" => "stop interrupt abort",
        "history" => "tasks find previous work runs",
        "memory" => "notes knowledge remember correct forget",
        "model" => "provider change llm",
        "permissions" => "allow deny access rules",
        "inbox" => "activity notifications news",
        "status" => "doctor runtime health",
        "detach" => "quit exit leave",
        _ => "",
    }
}

fn matching_actions(input: &str) -> Vec<(&'static str, &'static str)> {
    let word = input.split_whitespace().next().unwrap_or("");
    // Names that start with the word come first, then descriptions that mention it.
    let named = ACTIONS
        .into_iter()
        .filter(|(name, _)| name.starts_with(word));
    let described = ACTIONS.into_iter().filter(|(name, about)| {
        !name.starts_with(word) && (about.contains(word) || aliases(name).contains(word))
    });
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
    pub attention: Attention,
    pub composer: Composer,
    pub suggest: Suggest,
    pub focus: Option<(Asked, usize)>,
    pub home: bool,
    pub tile: Option<usize>,
    drafts: HashMap<String, Composer>,
    pub preview: (String, Vec<AttachmentView>),
    pub inspected: Option<Box<Inspected>>,
    inspecting: Option<(RunId, RunState)>,
    searching: String,
    back: Option<Box<Finder>>,
    lens_wanted: bool,
    pub wide: Cell<bool>,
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
            drafts: HashMap::new(),
            preview: (String::new(), Vec::new()),
            inspected: None,
            inspecting: None,
            searching: String::new(),
            back: None,
            lens_wanted: false,
            wide: Cell::new(false),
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

    pub(super) fn pet_facts(&self) -> Facts {
        let setup = match &self.overlay {
            Some(Overlay::Setup(setup)) => Some(setup),
            _ => None,
        };
        let active = self.active_run();
        let silent = active.is_some_and(|run| {
            !self.live.get(&run.id).is_some_and(|l| l.answered)
                && elapsed(run.created_at) >= SLOW_AFTER
        });
        Facts {
            lost: self.offline || setup.is_some_and(|s| s.error.is_some()),
            working: active.is_some(),
            listening: setup.is_some()
                || !self.composer.is_empty()
                || !self.attention.approvals().is_empty(),
            slow: silent,
        }
    }

    /// Why the local model looks unable to keep up with the shown task, from what was observed.
    pub(super) fn struggling(&self) -> Option<&'static str> {
        let local = self.workspace.as_ref().is_some_and(|w| {
            matches!(w.model, ModelSettings::OpenaiCompatible { .. }) && w.model.is_local()
        });
        let run = self
            .active_run()
            .filter(|r| local && r.status == RunState::Running && r.waiting.is_none())?;
        let silent = !self.live.get(&run.id).is_some_and(|l| l.answered);
        let age = elapsed(run.created_at);
        if self.pet.strained {
            Some("memory is nearly full")
        } else if silent && age >= SILENT_TOO_LONG {
            Some("the local model has not replied for over a minute")
        } else if age >= RUNNING_TOO_LONG {
            Some("this task is slow on the local model")
        } else {
            None
        }
    }

    // Idle creatures hold still once the user has been away a while.
    pub(super) fn avatar_clock(&self, mood: Mood) -> Option<u64> {
        self.pet
            .clock()
            .filter(|_| mood.busy() || !self.pet.dozing())
    }

    pub(super) fn mood_began(&self, name: &AgentName) -> Option<u64> {
        self.moods.get(name.as_str()).and_then(|(_, at)| *at)
    }

    fn notice_moods(&mut self) {
        let now = self.pet.clock();
        let current: Vec<(AgentName, Mood)> = self
            .agents
            .iter()
            .map(|agent| (agent.name.clone(), self.mood(agent)))
            .collect();
        for (name, mood) in current {
            let seen = self
                .moods
                .entry(name.as_str().to_owned())
                .or_insert((mood, None));
            if seen.0 != mood {
                *seen = (mood, now);
            }
        }
    }

    // Asked for when the shown profile changes, never on a timer.
    fn profile_effect(&mut self) -> Option<Effect> {
        if self.view != View::Team || self.overlay.is_some() {
            return None;
        }
        let agent = self.agents.get(self.team_index)?.name.clone();
        if self
            .profile
            .as_ref()
            .is_some_and(|(shown, _)| *shown == agent)
        {
            return None;
        }
        self.workspace.as_ref()?;
        self.profile = Some((agent.clone(), None));
        self.greeted = self.pet.clock();
        Some(Effect::Permissions {
            agent,
            change: None,
        })
    }

    pub(super) fn reading_text(&self) -> bool {
        self.view == View::Work && self.overlay.is_none() && !self.conversation.is_empty()
    }

    pub(super) fn mood(&self, agent: &AgentView) -> Mood {
        if self
            .attention
            .approvals()
            .iter()
            .any(|a| a.agent == agent.name)
        {
            return Mood::Waiting;
        }
        if let Some(run) = self.current_run(&agent.name) {
            return match run.status {
                RunState::Running => Mood::Working,
                _ => Mood::Waiting,
            };
        }
        let latest = self.runs.iter().find(|r| r.agent == agent.name);
        match latest {
            Some(run) if run.status == RunState::Failed => Mood::Failed,
            Some(run)
                if run.status == RunState::Completed && elapsed(run.created_at) < DONE_FOR =>
            {
                Mood::Done
            }
            _ if matches!(agent.status, AgentState::Resting | AgentState::Disabled) => {
                Mood::Sleeping
            }
            _ => Mood::Resting,
        }
    }

    pub(super) fn face(&self, theme: &Theme, name: &AgentName) -> Option<Span<'static>> {
        let agent = self.agents.iter().find(|a| a.name == *name)?;
        self.prefs
            .mascot
            .then(|| theme.face(agent.avatar, self.mood(agent), self.pet.clock()))
    }

    pub(super) fn copyable(&self) -> Vec<(String, String)> {
        let first = |text: &str| {
            let line = text.lines().find(|l| !l.trim().is_empty());
            line.unwrap_or_default().trim().to_owned()
        };
        let drafts = self
            .active_run()
            .and_then(|run| self.live.get(&run.id))
            .map(|live| ("draft", live.draft.as_str()));
        let answers = self
            .conversation
            .iter()
            .rev()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| ("answer", m.content.as_str()));
        let mut found = Vec::new();
        for (kind, text) in drafts
            .into_iter()
            .chain(answers)
            .filter(|(_, text)| !text.trim().is_empty())
            .take(COPYABLE)
        {
            found.push((format!("{kind}  {}", first(text)), text.to_owned()));
            for (language, code) in markdown::code_blocks(text) {
                found.push((format!("  code {language}  {}", first(&code)), code));
            }
        }
        found
    }

    /// When the screen next changes by itself, if ever.
    pub(super) fn next_frame(
        &self,
        mascot_drawn: bool,
        avatars: Option<Duration>,
    ) -> Option<Duration> {
        let work = self.overlay.is_none() && self.view == View::Work;
        let animated = self.overlay.is_none() && self.view != View::Memory;
        // A speech line expires even where there is no room for the cat.
        let shown = mascot_drawn || self.pet.says().is_some();
        let pet = shown.then(|| self.pet.frame(self.pet_facts()).1).flatten();
        // Elapsed time of running work counts up once a second.
        let clock = (work && self.active_run().is_some()).then_some(Duration::from_secs(1));
        let now = self.pet.now;
        let slide = self
            .slid
            .and_then(|(_, at)| SLIDE.checked_sub(now.saturating_duration_since(at)))
            .filter(|left| !left.is_zero())
            .map(|left| left.min(SLIDE / 3));
        let usage = self
            .usage_visible()
            .then(|| self.usage.due(now))
            .flatten()
            .filter(|wait| !wait.is_zero());
        let pulse = (animated && self.pulsing()).then(|| {
            let into =
                now.saturating_duration_since(self.epoch).as_millis() % motion::TICK.as_millis();
            motion::TICK - Duration::from_millis(into as u64)
        });
        [pet, clock, slide, avatars, usage, pulse]
            .into_iter()
            .flatten()
            .min()
    }

    pub(super) fn pulsing(&self) -> bool {
        !self.pet.still
            && !self.pet.strained
            && (self.view != View::Work || !self.conversation.is_empty())
            && self.runs.iter().any(|run| unfinished(run.status))
    }

    pub(super) fn spin(&self, theme: &Theme, offset: usize) -> &'static str {
        let frame = motion::frame(self.pet.now, self.epoch);
        motion::spinner(theme.glyphs, frame, offset, self.pet.still)
    }

    pub(super) fn usage_visible(&self) -> bool {
        self.prefs.usage
            && self.prefs.rail
            && self.wide.get()
            && self.view == View::Work
            && self.overlay.is_none()
            && !self.conversation.is_empty()
    }

    pub(super) fn sample_usage(&mut self) -> Option<Effect> {
        if !self.usage_visible() {
            self.usage.forget();
            return None;
        }
        if self.pet.strained || self.usage.due(self.pet.now) != Some(Duration::ZERO) {
            return None;
        }
        self.usage.asked = true;
        Some(Effect::Usage(self.usage.pid))
    }

    pub(super) fn opened(&mut self, workspace: WorkspaceView) {
        self.workspace = Some(workspace);
    }

    pub(super) fn onboard(&mut self) {
        self.overlay = Some(Overlay::Setup(Box::new(Setup::new())));
    }

    /// Something needs a model that is not set up yet.
    fn need_model(&mut self, why: &'static str) -> Vec<Effect> {
        let mut setup = Setup::new();
        setup.why = Some(why);
        self.overlay = Some(Overlay::Setup(Box::new(setup)));
        vec![Effect::Discover { refresh: false }]
    }

    fn new_agent(&mut self, form: NewAgent) -> Vec<Effect> {
        if self.exploring {
            return self.need_model("Choose a model before creating agents.");
        }
        self.overlay = Some(Overlay::NewAgent(form));
        vec![]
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
        self.current_run(&self.selected)
    }

    pub(super) fn current_run(&self, agent: &AgentName) -> Option<&RunView> {
        self.runs
            .iter()
            .rev()
            .find(|run| run.agent == *agent && unfinished(run.status))
    }

    pub(super) fn actions(&self, input: &str) -> Vec<(&'static str, &'static str)> {
        let mut actions = matching_actions(input);
        actions.retain(|(name, _)| self.refusal(name).is_none());
        actions
    }

    pub(super) fn unavailable(
        &self,
        input: &str,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        matching_actions(input)
            .into_iter()
            .filter_map(|(name, about)| Some((name, about, self.refusal(name)?)))
            .collect()
    }

    fn refusal(&self, action: &str) -> Option<&'static str> {
        match action {
            "cancel" => self.active_run().is_none().then_some("nothing is running"),
            "approvals" => self
                .attention
                .approvals()
                .is_empty()
                .then_some("nothing is being asked"),
            "context" => self.conversation.is_empty().then_some("no task here yet"),
            _ => None,
        }
    }

    fn latest(&self) -> Option<(RunId, RunState)> {
        self.conversation.last().map(|m| (m.run, m.run_status))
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

    pub(super) fn question(&mut self, run: Option<RunId>) {
        let approvals = self.attention.approvals();
        let asked = approvals
            .iter()
            .find(|a| run.is_some_and(|run| a.run == run))
            .or_else(|| approvals.first());
        self.overlay = asked.map(|a| Overlay::Question(a.operation));
    }

    fn permissions(&mut self, agent: AgentName) -> Vec<Effect> {
        self.overlay = Some(Overlay::Permissions(Permissions::new(agent.clone())));
        vec![Effect::Permissions {
            agent,
            change: None,
        }]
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
        self.quiet = false;
        let talking = self.selected.clone();
        let mut effects = self.handle(message);
        // A creature says hello when you turn to it.
        if self.selected != talking {
            self.greeted = self.pet.clock();
        }
        effects.extend(self.profile_effect());
        effects.extend(self.memory_effect());
        effects.extend(self.peek_effect());
        effects.extend(self.lookups());
        effects
    }

    /// Memory is read only while it is on screen.
    fn memory_effect(&mut self) -> Option<Effect> {
        let changed = self.memory.stale || self.memory.unpeeked();
        let shown = matches!(self.view, View::Memory | View::Team);
        let wanted = shown && changed && self.workspace.is_some();
        wanted.then(|| {
            self.memory.stale = false;
            self.memory.looked();
            Effect::Memory(self.memory.ask(None))
        })
    }

    fn peek_effect(&mut self) -> Option<Effect> {
        let (query, index) = match &self.overlay {
            None if self.view == View::Runs => ("", self.run_index),
            Some(Overlay::History { query, index }) => (query.as_str(), *index),
            _ => return None,
        };
        let run = tasks::matching(&self.runs, query).get(index)?.id;
        if self.peeking == Some(run) {
            return None;
        }
        self.peeking = Some(run);
        Some(Effect::Open(run))
    }

    fn runs_key(&mut self, code: KeyCode) -> Vec<Effect> {
        let found = tasks::matching(&self.runs, "");
        let last = found.len().saturating_sub(1);
        let at = self.run_index.min(last);
        let chosen = found.get(at).map(|run| (run.id, run.status));
        self.run_index = at;
        match code {
            KeyCode::Up => self.run_index = at.saturating_sub(1),
            KeyCode::Down => self.run_index = (at + 1).min(last),
            KeyCode::Enter => {
                if let Some((run, _)) = chosen {
                    return self.open(run, false);
                }
            }
            KeyCode::Char('c') => {
                if let Some((run, _)) = chosen {
                    self.lens_wanted = true;
                    return self.open(run, false);
                }
            }
            KeyCode::Char('s') => {
                if let Some((run, status)) = chosen
                    && unfinished(status)
                {
                    return self.open(run, true);
                }
            }
            KeyCode::Char('/') => {
                self.overlay = Some(Overlay::History {
                    query: String::new(),
                    index: 0,
                });
            }
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help),
            _ => {}
        }
        vec![]
    }

    fn starter_key(&mut self, code: KeyCode) -> Option<Vec<Effect>> {
        let fresh = self.conversation.is_empty() && self.runs.is_empty();
        if !fresh || !self.composer.is_empty() {
            self.starter = None;
            return None;
        }
        let last = welcome::STARTERS.len() - 1;
        match (code, self.starter) {
            (KeyCode::Down, at) => {
                self.starter = Some(at.map_or(0, |at| (at + 1).min(last)));
            }
            (KeyCode::Up, Some(at)) => self.starter = at.checked_sub(1),
            (KeyCode::Enter, Some(at)) => {
                self.starter = None;
                if at == last {
                    return Some(self.new_agent(NewAgent::new()));
                }
                if let Some((text, _)) = welcome::STARTERS.get(at) {
                    self.composer.insert(text);
                }
            }
            _ => {
                self.starter = None;
                return None;
            }
        }
        Some(vec![])
    }

    fn lookups(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.workspace.is_none() {
            return effects;
        }
        let query = match &self.overlay {
            Some(Overlay::Palette(finder)) => Some(finder.query(self)),
            _ => None,
        };
        if let Some(query) = query
            && query != self.searching
        {
            self.searching.clone_from(&query);
            if !query.is_empty() {
                effects.push(Effect::Search {
                    query,
                    scope: SearchScope::Everything,
                });
            }
        }
        if let Some(Trigger::Mention { query, .. }) = self.trigger() {
            let query = query.split('#').next().unwrap_or_default().to_owned();
            if self.suggest.asked.as_ref() != Some(&query) {
                self.suggest.asked = Some(query.clone());
                effects.push(Effect::Search {
                    query,
                    scope: SearchScope::FileNames,
                });
            }
        }
        let references = self.composer.references();
        if references != self.preview.0 {
            self.preview = (references.clone(), Vec::new());
            if !references.is_empty() {
                effects.push(Effect::Preview(references));
            }
        }
        effects
    }

    fn inspect(&mut self) -> Option<Effect> {
        let latest = self.latest();
        let running = latest.is_some_and(|(_, status)| unfinished(status));
        if latest == self.inspecting && !running {
            return None;
        }
        self.inspecting = latest;
        if latest.is_none() {
            self.inspected = None;
        }
        latest.map(|(run, _)| Effect::Inspect(run))
    }

    fn handle(&mut self, message: Msg) -> Vec<Effect> {
        match message {
            Msg::Key(key) => {
                self.pet.touch();
                self.key(key)
            }
            Msg::Greet => {
                self.pet.touch();
                self.pet.greet();
                self.greeted = self.pet.clock();
                vec![]
            }
            // Pasted text is inserted literally: it never runs a command or confirms anything.
            Msg::Paste(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                match &mut self.overlay {
                    None if self.view == View::Memory => self.memory.paste(&text),
                    None => {
                        self.composer.insert(&text);
                        self.dismiss_suggestions();
                    }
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
            Msg::Usage(Ok(sampled)) => {
                if self.usage_visible() {
                    self.quiet = !self.usage.record(sampled);
                } else {
                    self.usage.asked = false;
                    self.quiet = true;
                }
                vec![]
            }
            Msg::Usage(Err(_)) => {
                self.usage.failed(self.pet.now);
                vec![]
            }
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
                self.exploring = false;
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
                        self.acknowledged();
                        self.notice = None;
                        self.reading.follow();
                        self.pet.react(Act::Bounce);
                        let mut effects = self.follow(run);
                        effects.extend(self.refresh());
                        effects
                    }
                    Err(error) => {
                        let elsewhere = self
                            .pending
                            .as_ref()
                            .filter(|sent| sent.from != self.selected)
                            .map(|sent| sent.from.clone());
                        if let ClientError::Refused(_) = error {
                            self.pending = None;
                        }
                        self.failed(&error);
                        if let Some(from) = elsewhere {
                            self.notice =
                                Some(format!("not sent: {error}. your text is still in @{from}"));
                        }
                        vec![]
                    }
                }
            }
            Msg::Created(Ok(agent)) => {
                self.overlay = None;
                self.pet.react(Act::Bounce);
                self.pet.say(format!("hi, i'm {}.", agent.name));
                if !self.agents.iter().any(|a| a.name == agent.name) {
                    self.agents.push(agent.clone());
                }
                let created = format!("created @{}", agent.name);
                let effects = self.select(agent.name);
                self.notice = Some(created);
                effects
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
            Msg::Opened(Ok(report)) => {
                let id = report.run.id;
                let wanted = self.awaiting.take_if(|(run, _)| *run == id);
                match &mut self.overlay {
                    // A newer record of the task on screen keeps the reader's place.
                    Some(Overlay::Task(page)) if page.report.run.id == id => {
                        page.helper = page.helper.min(report.children.len().saturating_sub(1));
                        page.confirming &= unfinished(report.run.status);
                        page.report = report;
                    }
                    _ => {
                        // A reply nobody is waiting for any more opens nothing.
                        if let Some((_, stop)) = wanted {
                            let mut page = TaskPage::new(report);
                            page.confirming = stop && unfinished(page.report.run.status);
                            self.overlay = Some(Overlay::Task(page));
                            if std::mem::take(&mut self.lens_wanted) {
                                return vec![Effect::Context(id, None)];
                            }
                        } else if self.peeking == Some(id) {
                            self.peek = Some(Box::new(TaskPage::new(report)));
                        }
                    }
                }
                vec![]
            }
            Msg::Found(query, scope, Ok(found)) => {
                match (&mut self.overlay, scope) {
                    (Some(Overlay::Palette(finder)), SearchScope::Everything) => {
                        finder.searched = query;
                        finder.found = *found;
                    }
                    (_, SearchScope::FileNames) if self.suggest.asked.as_ref() == Some(&query) => {
                        self.suggest.files = found
                            .files
                            .into_iter()
                            .map(|f| {
                                if f.path.contains(['.', '/']) {
                                    f.path
                                } else {
                                    format!("./{}", f.path)
                                }
                            })
                            .collect();
                    }
                    _ => {}
                }
                vec![]
            }
            Msg::Chats(Ok(list)) => {
                if let Some(Overlay::Chats(chats)) = &mut self.overlay {
                    chats.receive(list);
                }
                vec![]
            }
            Msg::Previewed(references, Ok(files)) => {
                if self.preview.0 == references {
                    self.preview.1 = files;
                }
                vec![]
            }
            Msg::Inspected(Ok(inspected)) => {
                if self.inspecting.map(|(run, _)| run) == Some(inspected.report.run.id) {
                    self.inspected = Some(inspected);
                }
                vec![]
            }
            Msg::Edited(Ok(text)) => {
                self.composer.set(text.trim_end().to_owned());
                vec![]
            }
            Msg::Edited(Err(error)) => {
                self.notice = Some(error);
                vec![]
            }
            Msg::Found(.., Err(error))
            | Msg::Chats(Err(error))
            | Msg::Previewed(_, Err(error))
            | Msg::Inspected(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Context(Ok(view)) => {
                if let Some(Overlay::Task(page)) = &mut self.overlay
                    && page.report.run.id == view.run
                {
                    page.lens = Some(view);
                    page.scroll = 0;
                }
                vec![]
            }
            Msg::Memory(Ok(loaded)) => {
                self.memory.receive(loaded);
                vec![]
            }
            Msg::Memory(Err(error)) => {
                // A refused change leaves the screen behind what is stored.
                self.memory.stale |= matches!(error, ClientError::Refused(_));
                self.failed(&error);
                vec![]
            }
            Msg::Permissions(agent, result) => {
                match result {
                    Ok(rules) => {
                        if let Some((shown, held)) = &mut self.profile
                            && *shown == agent
                        {
                            *held = Some(rules.clone());
                        }
                        if let Some(Overlay::Permissions(page)) = &mut self.overlay
                            && page.agent == agent
                        {
                            page.rules = Some(rules);
                        }
                    }
                    Err(error) => self.failed(&error),
                }
                vec![]
            }
            Msg::Context(Err(error)) => {
                self.failed(&error);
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
            Msg::Progress(progress) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    setup.progressed(progress);
                }
                vec![]
            }
            Msg::Pulled(result) => match &mut self.overlay {
                Some(Overlay::Setup(setup)) => setup.downloaded(result.map_err(|e| e.to_string())),
                _ => vec![],
            },
            Msg::Discovered(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok(found) => setup.discovered(found),
                        Err(error) => setup.discovery_failed(error.to_string()),
                    }
                }
                vec![]
            }
            Msg::Listed(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok((access, list)) => setup.listed(access, list),
                        Err(error) => setup.failed(error.to_string()),
                    }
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
        self.announce(&snapshot.runs);
        self.runs = snapshot.runs;
        self.attention.apply(snapshot.activity);
        if let Some(Overlay::Question(operation)) = self.overlay
            && self.attention.approval(operation).is_none()
        {
            self.overlay = None;
            self.notice = Some("that question was already answered".to_owned());
        }
        self.notice_moods();
        // Rules and notes may have changed elsewhere; what shows them asks again.
        self.profile = None;
        self.memory.stale = true;
        if self
            .peek
            .as_ref()
            .is_some_and(|p| unfinished(p.report.run.status))
        {
            self.peeking = None;
        }

        // The daemon's record replaces any reason heard earlier on a follow stream.
        for run in &self.runs {
            if let Some(live) = self.live.get_mut(&run.id) {
                live.waiting.clone_from(&run.waiting);
            }
        }
        match snapshot.conversation {
            Some(conversation) => self.conversation = conversation,
            None => {
                let missing = format!("no agent named {}", self.selected);
                let mut effects = self.select(AgentName::main());
                self.notice = Some(missing);
                effects.extend(self.watch());
                return effects;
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
        // An open page follows the records it shows.
        match &self.overlay {
            Some(Overlay::Task(page)) if unfinished(page.report.run.status) => {
                effects.push(Effect::Open(page.report.run.id));
            }
            Some(Overlay::Permissions(page)) => effects.push(Effect::Permissions {
                agent: page.agent.clone(),
                change: None,
            }),
            _ => {}
        }
        effects.extend(self.inspect());
        if stale {
            effects.extend(self.refresh());
        }
        effects.extend(self.watch());
        effects
    }

    fn announce(&mut self, latest: &[RunView]) {
        let done = latest.iter().find(|run| {
            run.parent.is_none()
                && run.agent != self.selected
                && !unfinished(run.status)
                && self
                    .runs
                    .iter()
                    .any(|old| old.id == run.id && unfinished(old.status))
        });
        let Some(run) = done else {
            return;
        };
        let how = match run.status {
            RunState::Completed => "finished",
            RunState::Cancelled => "was stopped on",
            _ => "could not finish",
        };
        let what: String = run.input.chars().take(48).collect();
        self.notice = Some(format!("@{} {how} \"{what}\"  /home shows it", run.agent));
        self.pet.react(Act::Bounce);
    }

    fn live_update(&mut self, run: RunId, update: Update) -> Vec<Effect> {
        let live = self.live.entry(run).or_default();
        match update {
            Update::Draft { text } => {
                // The first words wake a cat that dozed off waiting.
                let first = !std::mem::replace(&mut live.answered, true);
                live.draft.push_str(&text);
                if first {
                    self.pet.react(Act::Wake);
                }
            }
            Update::Waiting { reason } => live.waiting = reason,
            // The question itself arrives with the next snapshot.
            Update::Blocked { reason } => {
                live.waiting = Some(reason);
                return self.refresh().into_iter().collect();
            }
            Update::DraftDiscarded { reason } => {
                live.draft.clear();
                live.note(format!("retrying: {reason}"));
            }
            Update::Tool { call, status } => {
                live.draft.clear();
                match status {
                    ToolStatus::Started => {
                        live.answered = true;
                        if ["read", "list", "search"]
                            .iter()
                            .any(|t| call.starts_with(t))
                        {
                            self.pet.react(Act::Curious);
                        }
                    }
                    ToolStatus::Succeeded => live.note(format!("✓ {call}")),
                    ToolStatus::Failed => live.note(format!("✗ {call}")),
                }
            }
            Update::Finished { run: finished } => {
                match finished.status {
                    RunState::Completed => {
                        self.pet.react(Act::Happy);
                        let took = Duration::from_secs(elapsed(finished.created_at));
                        self.finished = Some((run, took, self.pet.now));
                    }
                    RunState::Failed => self.pet.react(Act::Confused),
                    RunState::Queued
                    | RunState::Running
                    | RunState::Waiting
                    | RunState::Cancelled => {}
                }
                self.live.remove(&run);
                self.notice.take_if(|n| n == CANCELLING);
                return self.refresh().into_iter().collect();
            }
        }
        vec![]
    }

    fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let key = self.translated(key);
        // Moving on means a task asked for earlier must not pop up.
        self.awaiting = None;
        match key.code {
            KeyCode::Char('z') if control => return vec![Effect::Suspend],
            KeyCode::Char('r') if control && self.offline => return vec![Effect::Reconnect],
            KeyCode::Char('g') if control => {
                self.pet.greet();
                self.greeted = self.pet.clock();
                return vec![];
            }
            _ => {}
        }
        if self.overlay.is_some() && control && key.code == KeyCode::Char('d') {
            self.quit = true;
            return vec![];
        }
        // Actions are reachable from every page that holds nothing typed.
        let page = !matches!(
            self.overlay,
            None | Some(Overlay::Setup(_) | Overlay::NewAgent(_))
        );
        if page && control && key.code == KeyCode::Char('k') {
            self.overlay = Some(Overlay::Palette(Box::default()));
            return vec![];
        }
        // A held ctrl or alt is a shortcut, never a typed letter or an answer.
        let shortcut = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Char(c) if c != 'c');
        if shortcut
            && self
                .overlay
                .as_ref()
                .is_some_and(|o| !matches!(o, Overlay::Chats(_)))
        {
            return vec![];
        }
        if let Some(overlay) = self.overlay.take() {
            let page = matches!(overlay, Overlay::Task(_));
            let effects = self.overlay_key(overlay, key);
            if page && self.overlay.is_none() && effects.is_empty() {
                self.overlay = self.back.take().map(Overlay::Palette);
                self.searching.clear();
            }
            return effects;
        }
        if self.view == View::Memory {
            let typing = self.memory.typing.is_some() || self.memory.confirming;
            if control && key.code == KeyCode::Char('c') && typing {
                self.memory.cancel_input();
                return vec![];
            }
            if !control && let Some(effects) = self.memory_key(key.code) {
                return effects;
            }
        }
        if self.view == View::Work && self.overlay.is_none() {
            if control && key.code == KeyCode::Char('o') {
                self.steps.toggle_mode();
                return vec![];
            }
            if self.steps.handle(key.code, control) {
                return vec![];
            }
        }
        if self.view == View::Work
            && let Some(effects) = self
                .suggest_key(key)
                .or_else(|| self.lounge_key(key))
                .or_else(|| self.inline_key(key))
        {
            return effects;
        }
        match key.code {
            KeyCode::Char('r') if control => return self.act("raw", ""),
            KeyCode::Char('y') if control => {
                return match self.composer.selected() {
                    Some(text) => vec![Effect::Copy(text.to_owned())],
                    None => self.act("copy", ""),
                };
            }
            KeyCode::Char('b') if control => return self.act("agents", ""),
            KeyCode::Char('t') if control => return self.act("agents", ""),
            KeyCode::Char('l') if control => return self.act("runs", ""),
            KeyCode::Char('c') if control => return self.interrupt(),
            KeyCode::Char('d') if control && self.composer.is_empty() => self.quit = true,
            KeyCode::Char('k') if control => {
                self.overlay = Some(Overlay::Palette(Box::default()));
            }
            KeyCode::Char('a') if control && !self.attention.approvals().is_empty() => {
                self.question(None);
            }
            KeyCode::Tab => self.cycle(1),
            KeyCode::BackTab => self.cycle(3),
            KeyCode::Esc if self.view == View::Work && self.composer.helper.is_some() => {
                self.composer.helper = None;
            }
            KeyCode::Esc => {
                self.notice = None;
                self.view = View::Work;
            }
            KeyCode::PageUp => self.reading.scroll(8),
            KeyCode::PageDown => self.reading.scroll(-8),
            code => {
                return match self.view {
                    View::Work => self.compose(code, key.modifiers),
                    View::Team => self.team(code),
                    View::Runs => self.runs_key(code),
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

    /// `None` leaves the key to the shell.
    fn memory_key(&mut self, code: KeyCode) -> Option<Vec<Effect>> {
        let workspace = self.workspace.as_ref().map(|w| w.id)?;
        match self.memory.key(code, workspace, &self.selected) {
            memory::Key::Ignored => None,
            memory::Key::Done => Some(vec![]),
            memory::Key::Open(run) => Some(self.open(run, false)),
            memory::Key::Ask(ask) => {
                self.notice = None;
                Some(vec![Effect::Memory(ask)])
            }
        }
    }

    /// With vim keys on, `j` and `k` move in lists that take no typing.
    fn translated(&self, mut key: KeyEvent) -> KeyEvent {
        let listing = match &self.overlay {
            None => {
                matches!(self.view, View::Team | View::Runs)
                    || self.view == View::Memory && self.memory.typing.is_none()
            }
            Some(Overlay::Settings { .. } | Overlay::Task(_) | Overlay::Permissions(_)) => true,
            Some(Overlay::Setup(setup)) => setup.listing(),
            Some(_) => false,
        };
        if self.prefs.vim && listing && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('j') => key.code = KeyCode::Down,
                KeyCode::Char('k') => key.code = KeyCode::Up,
                _ => {}
            }
        }
        key
    }

    pub(super) fn show(&mut self, view: View) {
        if view != self.view && !self.pet.still {
            self.slid = Some((self.view, self.pet.now));
        }
        self.view = view;
    }

    fn cycle(&mut self, steps: usize) {
        let views = [View::Work, View::Memory, View::Team, View::Runs];
        let current = views.iter().position(|v| *v == self.view).unwrap_or(0);
        self.show(views[(current + steps) % views.len()]);
        self.notice = None;
    }

    /// Ctrl+C cancels the visible task, or clears the composer. It never stops other work.
    fn interrupt(&mut self) -> Vec<Effect> {
        if let Some(run) = self.active_run().map(|r| r.id) {
            self.notice = Some(CANCELLING.to_owned());
            return vec![Effect::Send(Request::Cancel { run })];
        }
        if self.composer.is_empty() {
            self.notice = Some("ctrl+d detaches".to_owned());
        }
        self.composer.clear();
        vec![]
    }

    fn picker(&mut self, filter: &str) {
        self.overlay = Some(Overlay::AgentPicker {
            filter: filter.to_owned(),
            index: 0,
        });
    }

    fn compose(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
        let control = modifiers.contains(KeyModifiers::CONTROL);
        let alt = modifiers.contains(KeyModifiers::ALT);
        let selecting = modifiers.contains(KeyModifiers::SHIFT);
        let word = control || alt;
        let tall = self.composer.contains('\n');
        if !control
            && !alt
            && let Some(effects) = self.starter_key(code)
        {
            return effects;
        }
        let length = self.composer.len();
        match code {
            KeyCode::Char('/') if self.composer.is_empty() && !control && !alt => {
                self.composer.insert("/");
                self.composer.command = true;
            }
            KeyCode::Backspace if self.composer.is_empty() => self.composer.helper = None,
            KeyCode::Char('?') if self.composer.is_empty() => self.overlay = Some(Overlay::Help),
            KeyCode::Char('j') if control => self.composer.insert("\n"),
            KeyCode::Char('w') if control => self.composer.erase(Move::WordLeft),
            KeyCode::Char('u') if control => self.composer.erase(Move::LineStart),
            KeyCode::Char('a') if control => self.composer.go(Move::LineStart, false),
            KeyCode::Char('e') if control => return self.act("editor", ""),
            KeyCode::Char('p') if control => self.composer.recall(true),
            KeyCode::Char('n') if control => self.composer.recall(false),
            KeyCode::Char('b') if alt => self.composer.go(Move::WordLeft, false),
            KeyCode::Char('f') if alt => self.composer.go(Move::WordRight, false),
            KeyCode::Char('@') if self.suggest.asking && self.composer == "@" => {}
            KeyCode::Char(c) if !control && !alt => {
                self.composer.insert(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Backspace if word => self.composer.erase(Move::WordLeft),
            KeyCode::Backspace => self.composer.erase(Move::Left),
            KeyCode::Delete => self.composer.erase(Move::Right),
            KeyCode::Left if word => self.composer.go(Move::WordLeft, selecting),
            KeyCode::Right if word => self.composer.go(Move::WordRight, selecting),
            KeyCode::Left => self.composer.go(Move::Left, selecting),
            KeyCode::Right => self.composer.go(Move::Right, selecting),
            KeyCode::Home => self.composer.go(Move::LineStart, selecting),
            KeyCode::End => self.composer.go(Move::LineEnd, selecting),
            KeyCode::Enter if alt || selecting => self.composer.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Up if tall => self.composer.go(Move::Up, selecting),
            KeyCode::Down if tall => self.composer.go(Move::Down, selecting),
            KeyCode::Up => self.reading.scroll(1),
            KeyCode::Down => self.reading.scroll(-1),
            _ => {}
        }
        if self.composer.len() != length {
            self.typed();
        }
        vec![]
    }

    pub(super) fn intent(&self) -> Intent<'_> {
        intent::read(
            &self.composer,
            self.composer.command,
            self.composer.helper.as_ref(),
            &self.agents,
        )
    }

    pub(super) fn submit(&mut self) -> Vec<Effect> {
        let draft = self.composer.to_string();
        let helper = self.composer.helper.clone();
        match intent::read(&draft, self.composer.command, helper.as_ref(), &self.agents) {
            Intent::Nothing => vec![],
            Intent::Action(line) => self.run_line(line),
            Intent::Switch(agent) => {
                self.composer.set(String::new());
                self.typed();
                self.switch_to(agent)
            }
            Intent::UnknownAgent(name) => {
                self.notice = Some(format!(
                    "no agent named @{name}; start with \\ to send it as text"
                ));
                vec![]
            }
            Intent::Send(text) => self.send(self.selected.clone(), None, text),
            Intent::SendTo(agent, text) => self.send(agent, None, text),
            Intent::Delegate(helper, text) => self.send(self.selected.clone(), Some(helper), text),
        }
    }

    fn run_line(&mut self, line: &str) -> Vec<Effect> {
        let word = line.split_whitespace().next().unwrap_or_default();
        match ACTIONS.into_iter().find(|(name, _)| *name == word) {
            Some((name, _)) => {
                self.composer.clear();
                self.typed();
                self.act(name, line)
            }
            None => {
                self.notice = Some(format!("there is no action called /{word}"));
                if word == line {
                    self.composer.clear();
                    self.typed();
                }
                vec![]
            }
        }
    }

    pub(super) fn switch_to(&mut self, agent: AgentName) -> Vec<Effect> {
        if agent == self.selected {
            self.notice = Some(format!("you are already talking to @{agent}"));
        }
        self.select(agent)
    }

    fn send(&mut self, agent: AgentName, helper: Option<AgentName>, text: &str) -> Vec<Effect> {
        if self.exploring {
            return self.need_model("Choose a model to send this. Your draft is kept.");
        }
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        if self.sending {
            return vec![];
        }
        let text = match TaskText::try_from(text.to_owned()) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(error.to_owned());
                return vec![];
            }
        };
        let request = match helper {
            Some(helper) => Request::Delegate {
                workspace,
                agent: agent.clone(),
                helper,
                text,
            },
            None => Request::Submit {
                workspace,
                agent: agent.clone(),
                text,
            },
        };
        // Retrying an unacknowledged task reuses its id, so it cannot run twice.
        let id = match &self.pending {
            Some(pending) if pending.request == request => pending.id,
            _ => new_request_id(),
        };
        self.pending = Some(Pending {
            id,
            request: request.clone(),
            from: self.selected.clone(),
            draft: self.composer.to_string(),
        });
        self.sending = true;
        let mut effects = if agent == self.selected {
            vec![]
        } else {
            self.select(agent)
        };
        self.home = false;
        effects.push(Effect::Submit { id, request });
        effects
    }

    fn acknowledged(&mut self) {
        let Some(sent) = self.pending.take() else {
            return;
        };
        let here = sent.from == self.selected;
        let composer = if here {
            Some(&mut self.composer)
        } else {
            self.drafts.get_mut(sent.from.as_str())
        };
        let Some(composer) = composer else {
            return;
        };
        composer.remember(&sent.draft);
        if *composer == sent.draft {
            composer.clear();
            if here {
                self.suggest = Suggest::default();
            }
        }
    }

    fn team(&mut self, code: KeyCode) -> Vec<Effect> {
        let chosen = self.agents.get(self.team_index).map(|a| a.name.clone());
        let current = chosen
            .as_ref()
            .and_then(|a| self.current_run(a))
            .map(|r| r.id);
        // The row after the last agent is "+ new".
        match code {
            KeyCode::Up | KeyCode::Left => {
                self.team_index = self.team_index.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Right => {
                self.team_index = (self.team_index + 1).min(self.agents.len());
            }
            // A working agent shows its task; a free one takes a new one.
            KeyCode::Enter => match (chosen, current) {
                (_, Some(run)) => return self.open(run, false),
                (Some(agent), None) => return self.select(agent),
                (None, None) => return self.new_agent(NewAgent::new()),
            },
            KeyCode::Char('s') => {
                if let Some(run) = current {
                    return self.open(run, true);
                }
            }
            KeyCode::Char('t') => {
                if let Some(agent) = chosen {
                    self.overlay = Some(Overlay::History {
                        query: format!("@{agent} "),
                        index: 0,
                    });
                }
            }
            KeyCode::Char('d') => self.model_details = !self.model_details,
            KeyCode::Char('m') => {
                if let Some(agent) = chosen {
                    self.memory.of(agent);
                    return self.act("memory", "");
                }
            }
            KeyCode::Char('c') => return self.act("model", ""),
            KeyCode::Char('p') => {
                if let Some(agent) = chosen {
                    return self.permissions(agent);
                }
            }
            KeyCode::Char('+') => return self.new_agent(NewAgent::new()),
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
                let downloading = setup.downloading();
                if cancel && !setup.back() {
                    // Without a workspace there is nothing to go back to.
                    self.quit = self.setup_only || (self.workspace.is_none() && !self.exploring);
                    return vec![];
                }
                let effects = match (cancel, downloading) {
                    (true, true) => vec![Effect::CancelPull],
                    (true, false) => vec![],
                    (false, _) => setup.key(key.code),
                };
                self.overlay = Some(Overlay::Setup(setup));
                if matches!(effects.as_slice(), [Effect::Later]) {
                    // On behalf of a command there is no workspace to look around in.
                    self.quit = self.setup_only;
                    self.exploring = self.workspace.is_none();
                    self.overlay = None;
                    return vec![];
                }
                effects
            }
            Overlay::Copy { index } => {
                let found = self.copyable();
                let last = found.len().saturating_sub(1);
                let index = match key.code {
                    _ if cancel => return vec![],
                    KeyCode::Up => index.saturating_sub(1),
                    KeyCode::Down => (index + 1).min(last),
                    KeyCode::Enter => {
                        return found
                            .into_iter()
                            .nth(index)
                            .map(|(_, text)| Effect::Copy(text))
                            .into_iter()
                            .collect();
                    }
                    _ => index,
                };
                self.overlay = Some(Overlay::Copy { index });
                vec![]
            }
            Overlay::Task(mut page) => {
                // Ctrl+C backs out here; it never stops the task being read.
                let code = if cancel { KeyCode::Esc } else { key.code };
                let act = page.key(code);
                let agent = page.report.run.agent.clone();
                let run = page.report.run.id;
                self.overlay = Some(Overlay::Task(page));
                match act {
                    tasks::Act::Stay => vec![],
                    tasks::Act::Context(call) => vec![Effect::Context(run, call)],
                    tasks::Act::Close => {
                        self.overlay = None;
                        vec![]
                    }
                    tasks::Act::Open(run) => self.open(run, false),
                    tasks::Act::Talk => {
                        self.overlay = None;
                        self.select(agent)
                    }
                    tasks::Act::Answer => {
                        self.question(Some(run));
                        vec![]
                    }
                    tasks::Act::Stop(run) => vec![Effect::Send(Request::Cancel { run })],
                }
            }
            ref other if cancel && !matches!(other, Overlay::Chats(_)) => vec![],
            Overlay::Help | Overlay::Status(_) => vec![],
            Overlay::Settings { mut index } => {
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(SETTINGS - 1),
                    KeyCode::Enter | KeyCode::Char(' ') => return self.change_setting(index),
                    _ => {}
                }
                self.overlay = Some(Overlay::Settings { index });
                vec![]
            }
            Overlay::ConfirmShutdown => {
                if key.code == KeyCode::Enter {
                    self.notice = Some("stopping…".to_owned());
                    return vec![Effect::Shutdown];
                }
                self.overlay = Some(Overlay::ConfirmShutdown);
                vec![]
            }
            Overlay::History {
                mut query,
                mut index,
            } => {
                let found = tasks::matching(&self.runs, &query);
                let chosen = found.get(index).map(|run| run.id);
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(found.len().saturating_sub(1)),
                    KeyCode::Char(c) => {
                        query.push(c);
                        index = 0;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::History { query, index });
                match chosen {
                    Some(run) if key.code == KeyCode::Enter => self.open(run, false),
                    _ => vec![],
                }
            }
            Overlay::Permissions(mut page) => {
                let ask = page.key(key.code, &self.agents);
                let agent = page.agent.clone();
                self.overlay = Some(Overlay::Permissions(page));
                match ask {
                    Ask::Nothing => vec![],
                    Ask::Show(agent) => vec![Effect::Permissions {
                        agent,
                        change: None,
                    }],
                    Ask::Change(tool, permission) => vec![Effect::Permissions {
                        agent,
                        change: Some((tool, permission)),
                    }],
                }
            }
            Overlay::AgentPicker {
                mut filter,
                mut index,
            } => {
                let agents: Vec<AgentName> = self
                    .picker_matches(&filter)
                    .into_iter()
                    .map(|a| a.name.clone())
                    .collect();
                match key.code {
                    KeyCode::Enter | KeyCode::Tab => {
                        return match agents.get(index) {
                            Some(agent) => self.select(agent.clone()),
                            None => vec![],
                        };
                    }
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(agents.len().saturating_sub(1)),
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
            Overlay::Chats(mut chats) => {
                let act = chats.key(key.code, key.modifiers);
                let (query, archived) = (chats.query.clone(), chats.archived);
                self.overlay = Some(Overlay::Chats(chats));
                match act {
                    chats::Act::Stay => vec![],
                    chats::Act::Close => {
                        self.overlay = None;
                        vec![]
                    }
                    chats::Act::Load => vec![Effect::Chats {
                        query,
                        archived,
                        change: None,
                    }],
                    chats::Act::New => {
                        self.overlay = None;
                        self.act("conversation", "")
                    }
                    chats::Act::Resume(session) => self.resume(&session),
                    chats::Act::Change(session, change) => vec![Effect::Chats {
                        query,
                        archived,
                        change: Some((session, change)),
                    }],
                }
            }
            Overlay::Question(operation) => {
                let Some(approval) = self.attention.approval(operation) else {
                    return vec![];
                };
                if key.code == KeyCode::Esc {
                    return vec![];
                }
                let Some(decision) = attention::answer(approval, key.code) else {
                    self.overlay = Some(Overlay::Question(operation));
                    return vec![];
                };
                // The daemon accepts one answer; another terminal may already have given it.
                if let Some(activity) = &mut self.attention.activity {
                    activity.approvals.retain(|a| a.operation != operation);
                }
                vec![Effect::Send(Request::Decide {
                    operation,
                    decision,
                })]
            }
            Overlay::Inbox { mut index } => {
                let items = self.attention.items();
                let chosen = items.get(index).map(|item| item.run.id);
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(items.len().saturating_sub(1)),
                    _ => {}
                }
                self.overlay = Some(Overlay::Inbox { index });
                match chosen {
                    Some(run) if key.code == KeyCode::Enter => self.open(run, false),
                    _ => vec![],
                }
            }
            Overlay::Palette(mut finder) => {
                let mut items = finder.items(self);
                match key.code {
                    KeyCode::Enter => {
                        if finder.index >= items.len() {
                            return vec![];
                        }
                        let item = items.swap_remove(finder.index);
                        return self.choose(item, finder);
                    }
                    KeyCode::Tab => finder.next_group(),
                    KeyCode::Up => finder.index = finder.index.saturating_sub(1),
                    KeyCode::Down => {
                        finder.index = (finder.index + 1).min(items.len().saturating_sub(1));
                    }
                    KeyCode::Char(c) => {
                        finder.input.push(c);
                        finder.index = 0;
                    }
                    KeyCode::Backspace => {
                        if finder.input.pop().is_none() {
                            return vec![];
                        }
                        finder.index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Palette(finder));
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

    fn choose(&mut self, item: Item, finder: Box<Finder>) -> Vec<Effect> {
        match item {
            Item::Action(_, _, Some(why)) => {
                self.notice = Some(why.to_owned());
                vec![]
            }
            Item::Action(action, ..) => self.act(action, &finder.input),
            Item::Agent(agent, _) => self.select(agent),
            Item::Session(session) => self.resume(&session),
            Item::Task(run) => {
                self.overlay = Some(Overlay::Palette(finder));
                let effects = self.open(run.id, false);
                if let Some(Overlay::Palette(finder)) = self.overlay.take() {
                    self.back = Some(finder);
                }
                effects
            }
            Item::Memory(memory) => {
                self.show(View::Memory);
                self.memory.reveal(memory.id);
                vec![]
            }
            Item::File(file) => {
                let line = file.line.map_or_else(String::new, |n| format!("#{n}"));
                let path = if file.path.contains(['.', '/']) {
                    file.path
                } else {
                    format!("./{}", file.path)
                };
                self.view = View::Work;
                self.composer.insert(&format!("@{path}{line} "));
                vec![]
            }
        }
    }

    fn resume(&mut self, session: &SessionView) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        self.overlay = None;
        let mut effects = self.select(session.agent.clone());
        self.conversation.clear();
        self.steps.reset();
        self.reading.follow();
        effects.push(Effect::Send(Request::ChangeSession {
            workspace,
            session: session.id,
            change: SessionChange::Open,
        }));
        effects
    }

    fn change_setting(&mut self, index: usize) -> Vec<Effect> {
        self.overlay = Some(Overlay::Settings { index });
        match index {
            1 => return self.permissions(self.selected.clone()),
            2 => {
                self.overlay = None;
                return self.act("memory", "");
            }
            3 => self.prefs.theme = self.prefs.theme.next(),
            4 => self.prefs.mascot = !self.prefs.mascot,
            5 => self.set_motion(!self.prefs.motion),
            6 => self.prefs.vim = !self.prefs.vim,
            7 => {
                self.overlay = Some(Overlay::Help);
                return vec![];
            }
            8 => self.prefs.mouse = !self.prefs.mouse,
            9 => return self.act("status", ""),
            _ => {
                self.onboard();
                return vec![Effect::Discover { refresh: false }];
            }
        }
        vec![Effect::SavePrefs]
    }

    fn set_motion(&mut self, motion: bool) {
        self.prefs.motion = motion;
        self.pet.still = self.reduced_motion || !motion;
    }

    pub(super) fn load_prefs(&mut self, prefs: Prefs, reduced_motion: bool) {
        self.prefs = prefs;
        self.reduced_motion = reduced_motion;
        self.set_motion(prefs.motion);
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

    pub(super) fn act(&mut self, action: &str, input: &str) -> Vec<Effect> {
        let mut arguments = input.split_whitespace().skip(1);
        match action {
            "new" => {
                let mut form = NewAgent::new();
                form.name = arguments.next().unwrap_or_default().to_owned();
                form.purpose = arguments.collect::<Vec<_>>().join(" ");
                form.on_purpose = !form.name.is_empty();
                return self.new_agent(form);
            }
            "approvals" => self.question(None),
            "inbox" => {
                self.attention.read = true;
                self.overlay = Some(Overlay::Inbox { index: 0 });
            }
            "switch" => {
                self.picker(arguments.next().unwrap_or_default().trim_start_matches('@'));
            }
            "attach" => {
                self.view = View::Work;
                self.begin_mention(false);
            }
            "inspect" => {
                if let Some((run, _)) = self.latest() {
                    return self.open(run, false);
                }
            }
            "home" => {
                self.show(View::Work);
                self.home = true;
                self.tile = None;
            }
            "ask" => {
                self.view = View::Work;
                let named = arguments
                    .next()
                    .and_then(|name| intent::find(&self.agents, name.trim_start_matches('@')))
                    .filter(|name| *name != self.selected);
                match named {
                    Some(agent) => self.composer.helper = Some(agent),
                    None => self.begin_mention(true),
                }
            }
            "sessions" => {
                let query = arguments.collect::<Vec<_>>().join(" ");
                self.overlay = Some(Overlay::Chats(Chats {
                    query: query.clone(),
                    ..Chats::default()
                }));
                return vec![Effect::Chats {
                    query,
                    archived: false,
                    change: None,
                }];
            }
            "context" => {
                if let Some((run, _)) = self.latest() {
                    self.lens_wanted = true;
                    return self.open(run, false);
                }
            }
            "agents" => {
                if self.wide.get() && self.view == View::Work {
                    self.prefs.rail = !self.prefs.rail;
                    return vec![Effect::SavePrefs];
                }
                self.show(View::Team);
            }
            "usage" => {
                self.prefs.usage = !self.prefs.usage;
                self.usage.forget();
                return vec![Effect::SavePrefs];
            }
            "editor" => {
                self.view = View::Work;
                return vec![Effect::Edit(self.composer.to_string())];
            }
            "conversation" => {
                if let Some(workspace) = self.workspace.as_ref().map(|w| w.id) {
                    self.view = View::Work;
                    self.conversation.clear();
                    self.steps.reset();
                    return vec![Effect::Send(Request::NewSession {
                        workspace,
                        agent: self.selected.clone(),
                    })];
                }
            }
            "cancel" => return self.interrupt(),
            "work" => self.show(View::Work),
            "team" => self.show(View::Team),
            "runs" => {
                let shown = (self.view == View::Work).then(|| self.latest()).flatten();
                self.show(View::Runs);
                if let Some((run, _)) = shown {
                    self.run_index = tasks::matching(&self.runs, "")
                        .iter()
                        .position(|r| r.id == run)
                        .unwrap_or(0);
                    return self.open(run, false);
                }
            }
            "memory" => self.show(View::Memory),
            "settings" => self.overlay = Some(Overlay::Settings { index: 0 }),
            "model" => {
                self.onboard();
                return vec![Effect::Discover { refresh: false }];
            }
            "history" | "resume" => {
                let mut query: String = arguments.collect::<Vec<_>>().join(" ");
                if action == "resume" {
                    query = format!("unfinished {query}");
                }
                self.overlay = Some(Overlay::History { query, index: 0 });
            }
            "permissions" => {
                let named = arguments.next().and_then(|name| {
                    self.agents
                        .iter()
                        .find(|a| a.name.as_str().eq_ignore_ascii_case(name))
                });
                let agent = named.map_or_else(|| self.selected.clone(), |a| a.name.clone());
                return self.permissions(agent);
            }
            "status" => {
                self.overlay = Some(Overlay::Status(vec!["checking…".to_owned()]));
                return vec![Effect::Status];
            }
            "help" => self.overlay = Some(Overlay::Help),
            "copy" => {
                if self.copyable().is_empty() {
                    self.notice = Some("nothing to copy yet".to_owned());
                } else {
                    self.overlay = Some(Overlay::Copy { index: 0 });
                }
            }
            "raw" => {
                self.raw = !self.raw;
                let state = if self.raw { "as written" } else { "rendered" };
                self.notice = Some(format!("answers shown {state}"));
            }
            "quiet" => {
                self.set_motion(!self.prefs.motion);
                let state = if self.prefs.motion { "on" } else { "off" };
                self.notice = Some(format!("mascot motion {state}"));
                return vec![Effect::SavePrefs];
            }
            "detach" => self.quit = true,
            "shutdown" => self.overlay = Some(Overlay::ConfirmShutdown),
            _ => {}
        }
        vec![]
    }
}

/// Rows of the settings panel that can be changed or opened.
pub(super) const SETTINGS: usize = 10;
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

pub(super) const fn unfinished(status: RunState) -> bool {
    matches!(
        status,
        RunState::Queued | RunState::Running | RunState::Waiting
    )
}
