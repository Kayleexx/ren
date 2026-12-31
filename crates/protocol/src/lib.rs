//! Versioned types shared by the daemon and its clients.

mod envelope;
mod error;
mod event;
mod id;
mod input;
mod kept;
mod local;
mod memory;
mod model;
mod objective;
mod receipt;
mod request;
pub mod state;
mod view;
mod work;

pub const REVISION: &str = env!("REN_REVISION");
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("REN_REVISION"), ")");

pub fn revision_time() -> u64 {
    env!("REN_REVISION_TIME").parse().unwrap_or(0)
}

pub use envelope::{
    MAX_FRAME_BYTES, MAX_REPLY_BYTES, Outcome, PROTOCOL_VERSION, ProtocolError, RequestEnvelope,
    ResponseEnvelope, decode_request, decode_response, encode, encode_reply,
};
pub use error::{ErrorBody, ErrorCategory, ErrorKind};
pub use event::{Event, EventCursor, EventKind, Timestamp};
pub use id::{
    AgentId, AttemptId, EventId, InvocationId, MemoryId, MessageId, OperationId, RequestId, RunId,
    SessionId, TaskId, WorkspaceId,
};
pub use input::{AgentName, MAX_PURPOSE_CHARS, MAX_TASK_BYTES, Purpose, TaskText};
pub use kept::{Holding, KeptItem, KeptView};
pub use local::{
    AppSignIn, Discovery, Download, Fit, HostedProvider, LocalModel, LocalServer, ModelList,
    ModelReport, PlanView, Price, PullProgress, RemoteModel,
};
pub use memory::{
    Author, ConnectionClaim, ConnectionEvidence, ConnectionQuery, ConnectionsView, EntitiesView,
    EntityMatch, EvidenceView, LearningMode, LearningUsage, LearningView, MAX_MEMORY_CHARS,
    MAX_TOPIC_CHARS, MAX_TOPICS, MemoryChange, MemoryDetail, MemoryDraft, MemoryEdit, MemoryKind,
    MemoryStatus, MemoryView, RevisionView, Urgency, UseView, topic,
};
pub use model::{
    CONTEXT_TOKENS, Endpoint, EnvVarName, ModelName, ModelSettings, OUTPUT_TOKENS, ServerKind,
    SignIn,
};
pub use objective::{
    Budget, HelperView, ModelSpend, ObjectiveAction, ObjectiveStop, ObjectiveView, Preset,
    RequirementState, RequirementView, Spent, Support,
};
pub use receipt::{Basis, Cost, Mark, ProofView, Receipt, ReceiptItem};
pub use request::{Erased, Request, Response};
pub use view::{
    ActivityItem, ActivityKind, ActivityView, AgentView, ApprovalKind, ApprovalView, Avatar,
    BlockState, BlockView, BrokenView, CheckResult, CheckView, ContextView, DaemonStatus, Decision,
    DiffView, DraftFile, DraftState, DraftView, EditView, Ending, FailedCall, FileChange,
    LOOK_AGAIN, LeftView, MessageView, MixedView, OwnModel, Permission, PermissionView, RepairStep,
    RepairView, ReportView, Role, RunReport, RunStep, RunView, Spend, StepAction, StoppedView,
    ToolStatus, UndoView, Update, WorkspaceView, named_test,
};
pub use work::{AttachmentView, FileHit, SearchScope, SearchView, SessionChange, SessionView};
