use crate::EventCursor;
use crate::{
    ActivityView, AgentName, AgentView, AttachmentView, Avatar, Budget, ConnectionQuery,
    ConnectionsView, ContextView, DaemonStatus, Decision, Discovery, EntitiesView, HostedProvider,
    LearningMode, LearningView, MemoryChange, MemoryDetail, MemoryDraft, MemoryEdit, MemoryId,
    MemoryView, MessageView, ModelList, ModelReport, ModelSettings, ObjectiveAction, ObjectiveView,
    OperationId, Permission, PermissionView, PlanView, PullProgress, Purpose, RunId, RunReport,
    RunView, SearchScope, SearchView, SessionChange, SessionId, SessionView, TaskText, Update,
    WorkspaceId, WorkspaceView,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The envelope's `request_id` is the idempotency key for `CreateAgent` and `Submit`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Status,
    /// Lists running local inference servers, their models and possible downloads.
    Discover {
        /// Also re-read download sizes from the public model registry.
        refresh: bool,
    },
    /// Downloads a listed model through Ollama, streaming `Pulling` then `Done`.
    /// Closing the connection cancels it.
    Pull {
        model: String,
    },
    /// Lists a hosted provider's models, from cache unless `refresh`.
    Models {
        provider: HostedProvider,
        refresh: bool,
    },
    Plan,
    SignIn,
    SignOut,
    /// Verifies a model. Only local servers are asked to generate, so nothing is billed.
    Probe {
        model: ModelSettings,
    },
    /// Registers a workspace, or updates its model, and ensures `main` exists.
    Setup {
        root: PathBuf,
        model: ModelSettings,
        make_default: bool,
    },
    Resolve {
        directory: PathBuf,
    },
    DefaultWorkspace,
    CreateAgent {
        workspace: WorkspaceId,
        name: AgentName,
        purpose: Purpose,
        #[serde(default)]
        avatar: Option<Avatar>,
    },
    AgentModel {
        workspace: WorkspaceId,
        name: AgentName,
        model: Option<crate::OwnModel>,
    },
    EditAgent {
        workspace: WorkspaceId,
        name: AgentName,
        purpose: Option<Purpose>,
        expected: u32,
        avatar: Option<Avatar>,
    },
    ListAgents {
        workspace: WorkspaceId,
    },
    Submit {
        workspace: WorkspaceId,
        agent: AgentName,
        text: TaskText,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        objective: Option<Budget>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        now: bool,
    },
    Objective {
        run: RunId,
        action: ObjectiveAction,
    },
    Continue {
        run: RunId,
    },
    Delegate {
        workspace: WorkspaceId,
        agent: AgentName,
        helper: AgentName,
        text: TaskText,
    },
    /// Streams [`Update`]s until the run finishes. Disconnecting does not cancel it.
    /// Stops the daemon. Unfinished runs stay recorded and resume when it next starts.
    Shutdown,
    /// Answered once an event newer than `after` exists, so clients need not poll.
    Watch {
        after: EventCursor,
    },
    Follow {
        run: RunId,
    },
    Cancel {
        run: RunId,
    },
    Keep {
        run: RunId,
        on: bool,
    },
    Check {
        workspace: WorkspaceId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        run: Option<RunId>,
    },
    Hurry {
        run: RunId,
    },
    ListRuns {
        workspace: WorkspaceId,
        limit: u32,
    },
    Conversation {
        workspace: WorkspaceId,
        agent: AgentName,
    },
    NewSession {
        workspace: WorkspaceId,
        agent: AgentName,
    },
    Sessions {
        workspace: WorkspaceId,
        query: Option<String>,
        archived: bool,
    },
    ChangeSession {
        workspace: WorkspaceId,
        session: SessionId,
        change: SessionChange,
    },
    Search {
        workspace: WorkspaceId,
        query: String,
        scope: SearchScope,
    },
    Attachments {
        workspace: WorkspaceId,
        agent: AgentName,
        text: String,
    },
    /// Open questions, and what happened after `after`.
    Activity {
        workspace: WorkspaceId,
        after: EventCursor,
    },
    /// Answers one open question. Only the first answer counts.
    Decide {
        operation: OperationId,
        decision: Decision,
    },
    Diff {
        operation: OperationId,
    },
    Undo {
        run: RunId,
    },
    UndoPreview {
        run: RunId,
    },
    Draft {
        run: RunId,
    },
    Apply {
        run: RunId,
        #[serde(default)]
        keep_mine: bool,
        #[serde(default)]
        partial: bool,
    },
    Discard {
        run: RunId,
    },
    DeleteTask {
        run: RunId,
    },
    Bypass {
        workspace: WorkspaceId,
        agent: AgentName,
    },
    Auto {
        run: RunId,
        on: bool,
    },
    SetWebSearch {
        service: Option<String>,
    },
    SetTestCommand {
        workspace: WorkspaceId,
        command: Option<String>,
    },
    Permissions {
        workspace: WorkspaceId,
        agent: AgentName,
    },
    SetPermission {
        workspace: WorkspaceId,
        agent: AgentName,
        tool: String,
        permission: Permission,
    },
    Inspect {
        run: RunId,
    },
    Context {
        run: RunId,
        call: Option<u32>,
    },
    /// Current notes, or those matching `query`; `history` also searches replaced revisions.
    Memories {
        workspace: WorkspaceId,
        query: Option<String>,
        history: bool,
        limit: u32,
    },
    Memory {
        workspace: WorkspaceId,
        memory: MemoryId,
    },
    Connections {
        workspace: WorkspaceId,
        agent: AgentName,
        query: ConnectionQuery,
    },
    Entities {
        workspace: WorkspaceId,
        agent: AgentName,
        text: String,
    },
    RebuildConnections,
    MemoryTimeline {
        workspace: WorkspaceId,
        limit: u32,
    },
    Remember {
        workspace: WorkspaceId,
        draft: MemoryDraft,
    },
    /// Refused if the note is no longer at revision `expected`.
    Revise {
        workspace: WorkspaceId,
        memory: MemoryId,
        expected: u32,
        edit: MemoryEdit,
    },
    Forget {
        workspace: WorkspaceId,
        memory: MemoryId,
        expected: u32,
    },
    /// Accepts or rejects a proposed note.
    Review {
        workspace: WorkspaceId,
        memory: MemoryId,
        accept: bool,
    },
    /// Reads, and with `set` changes, whether finished conversations are learned from.
    Learning {
        workspace: WorkspaceId,
        set: Option<LearningMode>,
        limit: Option<u64>,
    },
    Dream {
        workspace: WorkspaceId,
        deep: bool,
        stop: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Response {
    Status(DaemonStatus),
    Discovered(Discovery),
    Models(ModelList),
    Pulling(PullProgress),
    Plan(PlanView),
    SigningIn {
        address: String,
    },
    SignedOut {
        confirmed: bool,
    },
    Probed(ModelReport),
    Workspace(Box<WorkspaceView>),
    Agent(Box<AgentView>),
    Agents(Vec<AgentView>),
    /// The run is durably queued; it has not necessarily started.
    Accepted(RunId),
    Changed(EventCursor),
    /// The daemon is stopping with this many runs unfinished.
    Stopping(u32),
    Update(Update),
    Run(Box<RunView>),
    Kept(Vec<crate::KeptView>),
    Runs(Vec<RunView>),
    Conversation(Vec<MessageView>),
    Activity(ActivityView),
    Permissions(Vec<PermissionView>),
    Report(Box<RunReport>),
    Objective(Box<ObjectiveView>),
    Context(Box<ContextView>),
    Memories(Vec<MemoryView>),
    MemoryDetail(Box<MemoryDetail>),
    Connections(Box<ConnectionsView>),
    Entities(EntitiesView),
    Timeline(Vec<MemoryChange>),
    Learning(LearningView),
    Sessions(Vec<SessionView>),
    Found(Box<SearchView>),
    Attachments(Vec<AttachmentView>),
    Forgotten(Erased),
    Diff(Box<crate::DiffView>),
    Undone(crate::UndoView),
    Draft(Box<crate::DraftView>),
    Done,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Erased {
    pub notes: u32,
    pub left: Option<String>,
}
