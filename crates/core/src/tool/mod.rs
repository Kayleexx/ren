//! Registered tools. None changes anything outside Ren; any other name is never executed.

mod calc;
mod files;

pub use files::Sandbox;

use crate::model::{ToolCall, ToolSpec};
use protocol::Permission;
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write;

/// What running a tool can do, declared here and never by a model. It decides what may be
/// replayed after a crash.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect {
    Pure,
    ReadOnly,
    /// Changes only Ren's own database, in one transaction keyed by the operation.
    Internal,
    /// Reaches outside Ren. Never replayed when its outcome is unknown. No shipped tool does.
    External,
}

impl Effect {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pure => "pure",
            Self::ReadOnly => "read_only",
            Self::Internal => "internal",
            Self::External => "external",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    ListFiles,
    ReadFile,
    SearchFiles,
    Calculate,
    Sha256,
    /// Handled by the scheduler rather than `execute`.
    Delegate,
}

impl Tool {
    pub const ALL: [Self; 6] = [
        Self::ListFiles,
        Self::ReadFile,
        Self::SearchFiles,
        Self::Calculate,
        Self::Sha256,
        Self::Delegate,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::ListFiles => "list_files",
            Self::ReadFile => "read_file",
            Self::SearchFiles => "search_files",
            Self::Calculate => "calculate",
            Self::Sha256 => "sha256",
            Self::Delegate => "delegate",
        }
    }

    pub const fn effect(self) -> Effect {
        match self {
            Self::ListFiles | Self::ReadFile | Self::SearchFiles => Effect::ReadOnly,
            Self::Calculate | Self::Sha256 => Effect::Pure,
            Self::Delegate => Effect::Internal,
        }
    }

    /// Reading the workspace is allowed; involving another agent is asked about first.
    pub const fn default_permission(self) -> Permission {
        match self {
            Self::Delegate => Permission::Ask,
            _ => Permission::Allow,
        }
    }

    pub fn spec(self) -> ToolSpec {
        let path = json!({ "type": "string", "description": "path relative to the workspace" });
        let (description, properties, required) = match self {
            Self::ListFiles => (
                "List a workspace directory.",
                json!({ "path": path }),
                json!([]),
            ),
            Self::ReadFile => (
                "Read a text file in the workspace.",
                json!({ "path": path,
                        "offset": { "type": "integer", "description": "first line, from 1" },
                        "limit": { "type": "integer", "description": "number of lines" } }),
                json!(["path"]),
            ),
            Self::SearchFiles => (
                "Find lines containing a literal string.",
                json!({ "query": { "type": "string" }, "path": path }),
                json!(["query"]),
            ),
            Self::Calculate => (
                "Evaluate arithmetic with + - * / % ^ and parentheses.",
                json!({ "expression": { "type": "string" } }),
                json!(["expression"]),
            ),
            Self::Sha256 => (
                "SHA-256 of a text.",
                json!({ "text": { "type": "string" } }),
                json!(["text"]),
            ),
            Self::Delegate => (
                "Hand a self-contained part of the task to another agent and get its answer.",
                json!({ "agent": { "type": "string" }, "task": { "type": "string",
                        "description": "everything the other agent needs to know" } }),
                json!(["agent", "task"]),
            ),
        };
        ToolSpec {
            name: self.name(),
            description,
            parameters: json!({ "type": "object", "properties": properties,
                                "required": required, "additionalProperties": false }),
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.name() == name)
    }
}

/// The arguments of a delegation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub agent: String,
    pub task: String,
}

pub fn delegation(call: &ToolCall) -> Result<Delegation, String> {
    arguments(call)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct List {
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Read {
    path: String,
    offset: Option<usize>,
    limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Search {
    query: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Calculate {
    expression: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hash {
    text: String,
}

fn arguments<T: DeserializeOwned>(call: &ToolCall) -> Result<T, String> {
    if !call.arguments.is_object() {
        return Err("arguments must be a JSON object".to_owned());
    }
    T::deserialize(&call.arguments).map_err(|error| format!("invalid arguments: {error}"))
}

/// Runs a call, returning at most `limit` bytes. Errors are messages for the model.
pub fn execute(sandbox: &Sandbox, call: &ToolCall, limit: usize) -> Result<String, String> {
    let Some(tool) = Tool::named(&call.name) else {
        let known: Vec<&str> = Tool::ALL.iter().map(|tool| tool.name()).collect();
        return Err(format!(
            "unknown tool `{}`; available: {}",
            call.name,
            known.join(", ")
        ));
    };
    let mut output = match tool {
        Tool::Delegate => return Err("delegation is handled by the scheduler".to_owned()),
        Tool::ListFiles => {
            let args: List = arguments(call)?;
            sandbox.list(args.path.as_deref().unwrap_or("."))?
        }
        Tool::ReadFile => {
            let args: Read = arguments(call)?;
            sandbox.read(&args.path, args.offset, args.limit)?
        }
        Tool::SearchFiles => {
            let args: Search = arguments(call)?;
            sandbox.search(&args.query, args.path.as_deref().unwrap_or("."))?
        }
        Tool::Calculate => {
            let args: Calculate = arguments(call)?;
            calc::evaluate(&args.expression)?.to_string()
        }
        Tool::Sha256 => {
            let args: Hash = arguments(call)?;
            Sha256::digest(args.text.as_bytes())
                .iter()
                .fold(String::new(), |mut hex, byte| {
                    // Writing to a String cannot fail.
                    let _ = write!(hex, "{byte:02x}");
                    hex
                })
        }
    };
    if output.len() > limit {
        output.truncate(output.floor_char_boundary(limit));
        output.push_str("\n[truncated; read a smaller range]");
    }
    Ok(output)
}
