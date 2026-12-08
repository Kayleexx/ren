use crate::{AgentName, MemoryView, RunView, SessionId, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionView {
    pub id: SessionId,
    pub agent: AgentName,
    pub title: String,
    pub tasks: u32,
    pub updated_at: Timestamp,
    pub current: bool,
    pub archived: bool,
    pub excerpt: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionChange {
    Open,
    Rename { title: String },
    Archive { archived: bool },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileHit {
    pub path: String,
    pub line: Option<u32>,
    pub excerpt: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchScope {
    Everything,
    FileNames,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchView {
    pub sessions: Vec<SessionView>,
    pub tasks: Vec<RunView>,
    pub memories: Vec<MemoryView>,
    pub files: Vec<FileHit>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachmentView {
    pub path: String,
    pub from: Option<u32>,
    pub to: Option<u32>,
    pub bytes: u64,
    pub lines: u32,
    pub problem: Option<String>,
}
