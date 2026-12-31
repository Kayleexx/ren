use super::*;
use protocol::{
    Avatar, DiffView, EntitiesView, Erased, KeptView, UndoView, WorkspaceId, WorkspaceView,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum View {
    Work,
    Memory,
    Team,
    Runs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::tui) enum Click {
    Key(KeyCode),
    Ctrl(char),
    Act(&'static str),
    Busy(RunId, usize),
    Picker,
    View(View),
    Tile(usize),
    Open(usize),
    Row(usize),
    Mode(usize),
    Entry(usize),
    Run(RunId),
    Answer(OperationId),
    Decide(OperationId, usize),
    Follow(RunId, usize),
    Keep(RunId, usize),
    Review(RunId),
    Choose(usize),
}

#[derive(Debug)]
pub(in crate::tui) enum Overlay {
    Plan(Box<Plan>),
    Palette(Box<Finder>),
    Chats(Chats),
    Help(usize),
    Status(Vec<String>, usize),
    Settings {
        index: usize,
    },
    ConfirmShutdown,
    /// The oldest open question.
    Question(OperationId, usize),
    Bypass(Option<bool>),
    Undo(crate::tui::changes::Undoing),
    Undone(Box<UndoView>),
    Review(Box<crate::tui::review::Review>),
    Applied(Box<UndoView>),
    Sure(Box<crate::tui::sure::Sure>),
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
    YourName(String),
    TestCommand(String),
    Search(String),
    Setup(Box<Setup>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) enum Field {
    Name,
    Purpose,
    Creature,
}

#[derive(Debug)]
pub(in crate::tui) struct Editing {
    pub version: u32,
    pub purpose: String,
    pub avatar: Avatar,
}

#[derive(Debug)]
pub(in crate::tui) struct NewAgent {
    pub name: String,
    pub purpose: String,
    pub field: Field,
    pub creature: Option<u8>,
    pub editing: Option<Editing>,
    pub error: Option<String>,
    /// Kept across retries so a lost reply cannot create a second agent.
    pub(super) id: RequestId,
}

impl NewAgent {
    pub(super) fn new() -> Self {
        Self {
            name: String::new(),
            purpose: String::new(),
            field: Field::Name,
            creature: None,
            editing: None,
            error: None,
            id: new_request_id(),
        }
    }

    pub(super) fn edit(agent: &AgentView) -> Self {
        let purpose = if agent.purpose.ends_with('…') {
            String::new()
        } else {
            agent.purpose.clone()
        };
        Self {
            name: agent.name.to_string(),
            purpose: purpose.clone(),
            field: Field::Purpose,
            editing: Some(Editing {
                version: agent.version,
                purpose,
                avatar: agent.avatar,
            }),
            ..Self::new()
        }
    }

    pub(in crate::tui) fn fixed_look(&self) -> bool {
        self.editing.is_some() && self.name == "main"
    }

    pub(in crate::tui) fn avatar(&self) -> Option<Avatar> {
        let Some(creature) = self.creature else {
            return self.editing.as_ref().map(|editing| editing.avatar);
        };
        if let Some(editing) = &self.editing
            && editing.avatar.creature == creature
        {
            return Some(editing.avatar);
        }
        let seed: u32 = self.id.to_string().bytes().map(u32::from).sum();
        Some(Avatar {
            creature,
            colour: (seed % u32::from(Avatar::COLOURS)) as u8,
            face: (seed % u32::from(Avatar::FACES)) as u8,
        })
    }

    pub(super) fn step(&mut self, forward: bool) {
        let mut fields = vec![Field::Purpose];
        if self.editing.is_none() {
            fields.insert(0, Field::Name);
        }
        if !self.fixed_look() {
            fields.push(Field::Creature);
        }
        let at = fields.iter().position(|f| *f == self.field).unwrap_or(0);
        let by = if forward { 1 } else { fields.len() - 1 };
        self.field = fields[(at + by) % fields.len()];
    }

    pub(super) fn turn(&mut self, forward: bool) {
        let count = u16::from(Avatar::CREATURES) + 1;
        let at = self.creature.map_or(0, |creature| u16::from(creature) + 1);
        let by = if forward { 1 } else { count - 1 };
        self.creature = ((at + by) % count).checked_sub(1).map(|c| c as u8);
    }

    pub(super) fn text(&mut self) -> Option<&mut String> {
        match self.field {
            Field::Name => Some(&mut self.name),
            Field::Purpose => Some(&mut self.purpose),
            Field::Creature => None,
        }
    }
}

#[derive(Debug)]
pub(super) struct Pending {
    pub(super) id: RequestId,
    pub(super) request: Request,
    pub(super) from: AgentName,
    pub(super) draft: String,
}

#[derive(Debug, Default)]
pub(in crate::tui) struct Live {
    /// Whether the model has sent anything yet.
    pub answered: bool,
    pub draft: String,
    pub activity: VecDeque<String>,
    pub earlier: usize,
    pub waiting: Option<String>,
    pub busy: u8,
    pub since: Option<std::time::Instant>,
}

pub(super) const ACTIVITY_KEPT: usize = 200;

impl Live {
    pub(in crate::tui) fn doing(&self) -> &str {
        match &self.waiting {
            Some(reason) => reason,
            None if !self.draft.is_empty() => "writing",
            None if self.answered => "working",
            None => "waiting for the model",
        }
    }

    pub(super) fn note(&mut self, text: String) {
        if self.activity.len() >= ACTIVITY_KEPT {
            self.activity.pop_front();
            self.earlier += 1;
        }
        self.activity.push_back(text);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tui) struct Anchor {
    pub run: RunId,
    pub nth: usize,
    pub line: usize,
    pub height: usize,
    pub width: u16,
}

/// No anchor means following the newest line; only the view, which knows the lines, sets one.
#[derive(Debug, Default)]
pub(in crate::tui) struct Reading {
    pub anchor: Cell<Option<Anchor>>,
    /// Lines still to move, positive upwards.
    pub pending: Cell<isize>,
}

impl Reading {
    pub(in crate::tui) fn scroll(&self, up: isize) {
        self.pending.set(self.pending.get().saturating_add(up));
    }

    pub(in crate::tui) fn follow(&self) {
        self.anchor.set(None);
        self.pending.set(0);
    }
}

#[derive(Debug)]
pub(in crate::tui) struct Snapshot {
    pub workspace: Option<WorkspaceView>,
    pub agent: AgentName,
    pub agents: Vec<AgentView>,
    pub runs: Vec<RunView>,
    pub conversation: Option<Vec<MessageView>>,
    pub activity: Option<ActivityView>,
}

#[derive(Debug)]
pub(in crate::tui) enum Msg {
    Found(String, SearchScope, Result<Box<SearchView>, ClientError>),
    Chats(String, bool, Result<Vec<SessionView>, ClientError>),
    Previewed(String, Result<Vec<AttachmentView>, ClientError>),
    Inspected(Result<Box<Inspected>, ClientError>),
    Edited(Result<String, String>),
    Listed(Result<(HostedProvider, ModelList), ClientError>),
    Key(KeyEvent),
    Paste(String),
    Greet,
    Click(Click),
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
    SigningIn(String),
    SignedOut(Result<bool, ClientError>),
    Probed(Result<ModelReport, ClientError>),
    Status(Vec<String>),
    Opened(Result<Box<RunReport>, ClientError>),
    Context(Result<Box<ContextView>, ClientError>),
    Kept(Result<Vec<KeptView>, ClientError>),
    Again(RunId, Result<Vec<KeptView>, ClientError>),
    Memory(Result<Box<memory::Loaded>, ClientError>),
    Names(String, Result<EntitiesView, ClientError>),
    Permissions(AgentName, Result<Vec<PermissionView>, ClientError>),
    Diff(OperationId, Result<Box<DiffView>, ClientError>),
    Undone(Result<UndoView, ClientError>),
    UndoSeen(RunId, Result<UndoView, ClientError>),
    Drafted(RunId, Result<protocol::DraftView, ClientError>),
    Applied(RunId, Result<UndoView, ClientError>),
    Discarded(
        Option<(AgentName, String)>,
        Result<protocol::DraftView, ClientError>,
    ),
    Deleted(RunId, Result<Erased, ClientError>),
    BypassEnded(RequestId, Result<(), ClientError>),
    Stopped(Result<(), ClientError>),
    Priced(bool),
}

#[derive(Debug)]
pub(in crate::tui) enum Effect {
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
    Prices(HostedProvider, String),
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
        variable: Option<String>,
    },
    Discover {
        refresh: bool,
    },
    SignIn,
    SignOut,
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
    Keep(WorkspaceId, RunId),
    Again(WorkspaceId, RunId),
    Memory(Box<memory::Ask>),
    Names(AgentName, String),
    Permissions {
        agent: AgentName,
        change: Option<(String, Permission)>,
    },
    Diff(OperationId),
    Undo(RunId),
    Draft(RunId),
    Apply(RunId, bool, bool),
    Discard(RunId, Option<(AgentName, String)>),
    UndoPreview(RunId),
    Delete(RunId),
    Bypass(RequestId, AgentName),
    EndBypass,
    Shutdown,
    Suspend,
}
