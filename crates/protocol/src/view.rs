use crate::{
    AgentId, AgentName, ModelSettings, RunId, Timestamp, WorkspaceId,
    state::{AgentState, RunState},
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub daemon_version: String,
    pub pid: u32,
    pub schema_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceView {
    pub id: WorkspaceId,
    pub root: PathBuf,
    pub model: ModelSettings,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentView {
    pub id: AgentId,
    pub name: AgentName,
    pub purpose: String,
    pub status: AgentState,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunView {
    pub id: RunId,
    pub agent: AgentName,
    /// Truncated in lists.
    pub input: String,
    pub status: RunState,
    /// Present only once accepted; omitted in lists.
    pub result: Option<String>,
    pub error: Option<String>,
    pub created_at: Timestamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

impl Role {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::Tool => "tool",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Self::System, Self::User, Self::Assistant, Self::Tool]
            .into_iter()
            .find(|role| role.as_str() == text)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageView {
    pub run: RunId,
    pub run_status: RunState,
    pub role: Role,
    pub content: String,
    /// Names and arguments of tools this assistant turn requested.
    pub tools: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Started,
    Succeeded,
    Failed,
}

/// Live progress of a run. Draft text is provisional until `Finished`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Update {
    Draft {
        text: String,
    },
    /// Why the run has not started, or `None` once it has.
    Waiting {
        reason: Option<String>,
    },
    DraftDiscarded {
        reason: String,
    },
    Tool {
        call: String,
        status: ToolStatus,
    },
    Finished {
        run: RunView,
    },
}
