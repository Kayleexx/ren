//! Durable events. An event commits in the same transaction as the state it describes.
//! Clients order and resume by [`EventCursor`], never by time, and deduplicate by [`EventId`].

use crate::{AgentId, EventId, MemoryId, RunId, WorkspaceId};
use serde::{Deserialize, Serialize};

/// Milliseconds since the Unix epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Timestamp(pub i64);

/// Strictly increasing position in the event log; `START` precedes every event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventCursor(pub i64);

impl EventCursor {
    pub const START: Self = Self(0);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum EventKind {
    DaemonStarted,
    DaemonStopped,
    WorkspaceConfigured { workspace: WorkspaceId },
    SessionStarted { agent: AgentId },
    AgentCreated { agent: AgentId },
    AgentEdited { agent: AgentId },
    RunQueued { run: RunId },
    RunStarted { run: RunId },
    RunRecovered { run: RunId },
    RunCompleted { run: RunId },
    KeptChanged { run: RunId },
    RunFailed { run: RunId },
    RunCancelled { run: RunId },
    RunDeleted { run: RunId },
    RunWaiting { run: RunId },
    RunRepaired { run: RunId },
    PermissionChanged { agent: AgentId },
    MemoryChanged { memory: MemoryId },
    ConnectionsRebuilding,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub cursor: EventCursor,
    pub id: EventId,
    pub recorded_at: Timestamp,
    pub kind: EventKind,
}
