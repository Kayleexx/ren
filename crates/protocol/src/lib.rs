//! Versioned types shared by the daemon and its clients.

mod envelope;
mod error;
mod event;
mod id;

pub use envelope::{
    DaemonStatus, ErrorBody, MAX_FRAME_BYTES, Outcome, PROTOCOL_VERSION, ProtocolError, Request,
    RequestEnvelope, Response, ResponseEnvelope, decode_request, decode_response, encode,
};
pub use error::ErrorCategory;
pub use event::{Event, EventCursor, EventKind, Timestamp};
pub use id::{
    AgentId, AttemptId, EventId, InvocationId, MessageId, OperationId, RequestId, RunId, SessionId,
    TaskId, WorkspaceId,
};
