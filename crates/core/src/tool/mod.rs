//! Registered tools. Only `edit_file` and `create_file` change anything outside Ren; any other
//! name is never executed.

mod calc;
pub(crate) mod evidence;
mod files;
pub(crate) use files::{GENERATED, MASKED, Overrides, hidden, holds_secrets};

pub(crate) use files::{
    Allowed, CHANGED, CHANGED_SINCE, MAX_REFERENCES, MISSING, OPEN, Place, Standing, Taken, Took,
    digest, full, outside, place_of, temporary,
};
pub use files::{Change, Reference, Sandbox, Staged, holds_key, references};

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
    /// Reaches outside Ren. Never replayed when its outcome is unknown.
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
    /// Handled by storage rather than `execute`, as is `Remember`.
    RecallMemory,
    Remember,
    /// Not callable: whether the agent may read the project's shared notes.
    SharedMemory,
    Progress,
    StopHelper,
    NoteDecision,
    WebSearch,
    WebFetch,
    EditFile,
    CreateFile,
    RemoveFile,
    RunCommand,
    InstallPackages,
    EditFiles,
}

impl Tool {
    pub const ALL: [Self; 9] = [
        Self::ListFiles,
        Self::ReadFile,
        Self::SearchFiles,
        Self::Calculate,
        Self::Sha256,
        Self::Delegate,
        Self::RecallMemory,
        Self::Remember,
        Self::SharedMemory,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::ListFiles => "list_files",
            Self::ReadFile => "read_file",
            Self::SearchFiles => "search_files",
            Self::Calculate => "calculate",
            Self::Sha256 => "sha256",
            Self::Delegate => "delegate",
            Self::RecallMemory => "recall_memory",
            Self::Remember => "remember",
            Self::SharedMemory => "shared_memory",
            Self::Progress => "progress",
            Self::StopHelper => "stop_helper",
            Self::NoteDecision => "note_decision",
            Self::WebSearch => "web_search",
            Self::WebFetch => "web_fetch",
            Self::EditFile => "edit_file",
            Self::CreateFile => "create_file",
            Self::RemoveFile => "remove_file",
            Self::RunCommand => "run_command",
            Self::InstallPackages => "install_packages",
            Self::EditFiles => "edit_files",
        }
    }

    pub const fn effect(self) -> Effect {
        match self {
            Self::ListFiles
            | Self::ReadFile
            | Self::SearchFiles
            | Self::RecallMemory
            | Self::SharedMemory
            | Self::WebSearch
            | Self::WebFetch
            | Self::RunCommand
            | Self::InstallPackages => Effect::ReadOnly,
            Self::Calculate | Self::Sha256 => Effect::Pure,
            Self::Delegate
            | Self::Remember
            | Self::Progress
            | Self::StopHelper
            | Self::NoteDecision => Effect::Internal,
            Self::EditFile | Self::CreateFile | Self::RemoveFile | Self::EditFiles => {
                Effect::External
            }
        }
    }

    /// Reading the workspace and an agent's own notes is allowed; involving another agent is
    /// asked about first, and shared notes are closed until the user opens them.
    pub const fn default_permission(self) -> Permission {
        match self {
            Self::Delegate
            | Self::EditFile
            | Self::CreateFile
            | Self::RemoveFile
            | Self::InstallPackages
            | Self::EditFiles => Permission::Ask,
            Self::SharedMemory => Permission::Deny,
            _ => Permission::Allow,
        }
    }

    pub fn spec(self) -> ToolSpec {
        let path = json!({ "type": "string" });
        let anywhere = json!({ "type": "string",
                               "description": "~/ or / path: user is asked" });
        let (description, properties, required) = match self {
            Self::WebSearch => (
                "Search the web when project and notes fall short or facts change. No secrets or \
                 file text.",
                json!({ "query": { "type": "string" } }),
                json!(["query"]),
            ),
            Self::WebFetch => (
                "Read a web page. An address nobody gave is asked about.",
                json!({ "url": { "type": "string" },
                        "from": { "type": "integer", "description": "skip characters" } }),
                json!(["url"]),
            ),
            Self::ListFiles => (
                "List a workspace directory.",
                json!({ "path": anywhere }),
                json!([]),
            ),
            Self::ReadFile => (
                "Read a text file.",
                json!({ "path": path,
                        "offset": { "type": "integer", "description": "first line, from 1" },
                        "limit": { "type": "integer" },
                        "byte": { "type": "integer", "description": "start at byte" } }),
                json!(["path"]),
            ),
            Self::SearchFiles => (
                "Search text or regex; a bad regex is text. Lowercase ignores case.",
                json!({ "query": { "type": "string" }, "path": path }),
                json!(["query"]),
            ),
            Self::Calculate => (
                "Arithmetic: + - * / % ^ ().",
                json!({ "expression": { "type": "string" } }),
                json!(["expression"]),
            ),
            Self::Sha256 => (
                "SHA-256 of a text.",
                json!({ "text": { "type": "string" } }),
                json!(["text"]),
            ),
            Self::Delegate => (
                "Give another agent a self-contained part of the task.",
                json!({ "agent": { "type": "string" }, "task": { "type": "string",
                        "description": "all it needs to know" } }),
                json!(["agent", "task"]),
            ),
            Self::RecallMemory => (
                "Search your notes.",
                json!({ "query": { "type": "string" }, "topic": { "type": "string" } }),
                json!(["query"]),
            ),
            Self::Remember => (
                "Keep a fact in the user's words. No secrets or guesses.",
                json!({ "content": { "type": "string" },
                        "kind": { "type": "string", "enum": ["fact", "method"] },
                        "topics": { "type": "array", "items": { "type": "string" } } }),
                json!(["content"]),
            ),
            Self::SharedMemory | Self::InstallPackages | Self::EditFiles => {
                ("", json!({}), json!([]))
            }
            Self::RunCommand => (
                "Run a shell command in a copy of the project. Changes wait for the user; ignored \
                 files do not last to the next command, so chain steps with &&. Hidden and secret \
                 files look empty there.",
                json!({ "command": { "type": "string" }, "packages": { "type": "boolean",
                    "description": "download from package registries; asks the user" } }),
                json!(["command"]),
            ),
            Self::EditFile => (
                "Replace text in a project file you have read.",
                json!({ "path": path,
                        "old": { "type": "string",
                                 "description": "exact text found once, no line numbers; empty for an empty file" },
                        "new": { "type": "string" } }),
                json!(["path", "old", "new"]),
            ),
            Self::CreateFile => (
                "Make a new project file.",
                json!({ "path": path, "content": { "type": "string" } }),
                json!(["path", "content"]),
            ),
            Self::RemoveFile => (
                "Delete a file, or move it to `to`.",
                json!({ "path": path, "to": path }),
                json!(["path"]),
            ),
            Self::NoteDecision => (
                "Note choices you made for the user and things you left out.",
                json!({ "choices": { "type": "array", "items": { "type": "object", "properties": {
                        "choice": { "type": "string" },
                        "skipped": { "type": "boolean" },
                        "instead_of": { "type": "string" },
                        "why": { "type": "string" },
                        "files": { "type": "array", "items": { "type": "string" } },
                        "relied_on": { "type": "array", "items": { "type": "string" } },
                        "unclear": { "type": "boolean" },
                        "quote": { "type": "string",
                                   "description": "exact words of the user or a project rule asking for it" } },
                    "required": ["choice"] } } }),
                json!(["choices"]),
            ),
            Self::Progress => (
                "Record requirements, several at once; mark each done with evidence, or blocked or \
                 dropped with why. Notes outlast old results.",
                json!({ "updates": { "type": "array", "items": { "type": "object", "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string", "description": "what must be true; once; 300 max" },
                        "state": { "type": "string", "enum": ["pending", "done", "blocked", "dropped"] },
                        "evidence": { "type": "array", "items": { "type": "string" },
                                      "description": "call or report ids, or exact quotes; [\"none\"] if nothing can show it, saying why in note (unchecked)" },
                        "note": { "type": "string" },
                        "after": { "type": "array", "items": { "type": "string" },
                                   "description": "ids to do first; end with ? if it may fail" },
                        "check": { "type": "object", "description": "file must contain text",
                            "properties": {
                            "path": { "type": "string" }, "contains": { "type": "string" } },
                            "required": ["path", "contains"] } },
                    "required": ["id", "state"] } } }),
                json!(["updates"]),
            ),
            Self::StopHelper => (
                "Stop an unneeded helper.",
                json!({ "call": { "type": "string", "description": "id of the delegate call" } }),
                json!(["call"]),
            ),
        };
        ToolSpec {
            name: self.name(),
            description,
            parameters: json!({ "type": "object", "properties": properties,
                                "required": required }),
        }
    }

    pub const OBJECTIVE: [Self; 2] = [Self::Progress, Self::StopHelper];

    pub const NOTE: [Self; 1] = [Self::NoteDecision];

    pub const WEB: [Self; 2] = [Self::WebSearch, Self::WebFetch];

    pub const EDIT: [Self; 3] = [Self::EditFile, Self::CreateFile, Self::RemoveFile];

    pub const RUN: [Self; 1] = [Self::RunCommand];

    pub const fn edits(self) -> bool {
        matches!(self, Self::EditFile | Self::CreateFile | Self::RemoveFile)
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .chain(Self::OBJECTIVE)
            .chain(Self::NOTE)
            .chain(Self::WEB)
            .chain(Self::EDIT)
            .chain(Self::RUN)
            .chain([Self::InstallPackages, Self::EditFiles])
            .find(|tool| tool.name() == name)
    }
}

/// The arguments of a delegation.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Delegation {
    pub agent: String,
    pub task: String,
    #[serde(default, deserialize_with = "listed")]
    pub requirements: Vec<String>,
}

pub fn listed<'de, D: serde::Deserializer<'de>>(from: D) -> Result<Vec<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Given {
        Many(Vec<String>),
        One(String),
    }
    Ok(match Given::deserialize(from)? {
        Given::Many(items) => items,
        Given::One(text) => serde_json::from_str::<Vec<String>>(&text).unwrap_or_else(|_| {
            text.split(',')
                .map(|part| part.trim().to_owned())
                .filter(|part| !part.is_empty())
                .collect()
        }),
    })
}

pub fn delegation(call: &ToolCall) -> Result<Delegation, String> {
    arguments(call)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recollection {
    pub query: String,
    pub topic: Option<String>,
}

pub fn recollection(call: &ToolCall) -> Result<Recollection, String> {
    arguments(call)
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Remembering {
    pub content: String,
    pub kind: Option<String>,
    #[serde(default)]
    pub topics: Vec<String>,
}

pub fn remembering(call: &ToolCall) -> Result<Remembering, String> {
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
    byte: Option<u64>,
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: String,
    old: String,
    new: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Create {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    path: String,
    to: Option<String>,
}

pub(crate) fn stage(
    sandbox: &Sandbox,
    call: &ToolCall,
    seen: impl FnOnce(&str) -> Result<(), String>,
) -> Result<Staged, String> {
    if call.name == Tool::CreateFile.name() {
        let args: Create = arguments(call)?;
        return sandbox.stage_create(&args.path, &args.content);
    }
    if call.name == Tool::RemoveFile.name() {
        let args: Remove = arguments(call)?;
        let to = args.to.as_deref().filter(|to| !to.is_empty());
        if to.is_none()
            && let Err(reason) = seen(&sandbox.editable(&args.path)?)
            && reason == CHANGED
        {
            return Err(reason);
        }
        return sandbox.stage_remove(&args.path, to);
    }
    let args: Edit = arguments(call)?;
    let path = sandbox.editable(&args.path)?;
    let staged = sandbox.stage_edit(&path, &args.old, &args.new);
    seen(&path)?;
    let staged = staged?;
    match &staged.change.before {
        Some(before) if !sandbox.holds(&path, before) => Err(CHANGED.to_owned()),
        _ => Ok(staged),
    }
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
    if matches!(tool, Tool::ListFiles | Tool::ReadFile | Tool::SearchFiles)
        && let Some(path) = call.arguments.get("path").and_then(|p| p.as_str())
        && let Some((folder, rest, inner)) = sandbox.mounted(tool.name(), path)
    {
        let mut moved = call.clone();
        moved.arguments["path"] = rest.into();
        let found = execute(&inner, &moved, limit)?;
        if tool != Tool::SearchFiles {
            return Ok(found);
        }
        let lines = found.lines().map(|line| {
            if line.starts_with('[') || !line.contains(':') {
                line.to_owned()
            } else {
                format!("{}/{line}", folder.display())
            }
        });
        return Ok(lines.collect::<Vec<_>>().join("\n"));
    }
    let mut output = match tool {
        Tool::Delegate
        | Tool::RecallMemory
        | Tool::Remember
        | Tool::SharedMemory
        | Tool::Progress
        | Tool::StopHelper
        | Tool::NoteDecision
        | Tool::WebSearch
        | Tool::WebFetch
        | Tool::EditFile
        | Tool::CreateFile
        | Tool::RemoveFile
        | Tool::RunCommand
        | Tool::InstallPackages
        | Tool::EditFiles => {
            return Err(format!("`{}` is not run here", call.name));
        }
        Tool::ListFiles => {
            let args: List = arguments(call)?;
            sandbox.list(args.path.as_deref().unwrap_or("."))?
        }
        Tool::ReadFile => {
            let args: Read = arguments(call)?;
            sandbox.read(&args.path, args.offset, args.limit, args.byte, limit)?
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
    omit_middle(&mut output, limit);
    Ok(output)
}

const MARKER_ROOM: usize = 200;

pub(crate) fn omit_middle(text: &mut String, limit: usize) {
    if text.len() <= limit {
        return;
    }
    let total = text.len();
    let side = limit.saturating_sub(MARKER_ROOM) / 2;
    let mut head = text.floor_char_boundary(side);
    if let Some(end) = text[..head].rfind('\n').filter(|end| *end >= head / 2) {
        head = end + 1;
    }
    let mut tail = text.ceil_char_boundary(total - side);
    if let Some(start) = text[tail..].find('\n').filter(|start| *start < side / 2) {
        tail += start + 1;
    }
    let first = text[..head].matches('\n').count() + 1;
    let last = first
        + text[head..tail]
            .trim_end_matches('\n')
            .matches('\n')
            .count();
    let recover = if text[head..tail].contains('\n') {
        format!(
            "lines {first}-{last} of this result; read_file with offset and limit shows any part"
        )
    } else {
        format!("inside line {first} of this result; read_file with byte shows any part")
    };
    let marker = format!(
        "\n[truncated: {} of {total} bytes left out here, {recover}]\n",
        tail - head
    );
    text.replace_range(head..tail, &marker);
}

pub(crate) fn matched(output: &str, text: &str) -> bool {
    output.lines().any(|line| {
        line.split_once(": ")
            .is_some_and(|(_, shown)| crate::quote::contains_whole(shown, text))
    })
}

#[cfg(test)]
mod size {
    use super::*;

    #[test]
    fn tool_definitions_stay_small_since_every_call_resends_them() -> Result<(), serde_json::Error>
    {
        let mut total = 0;
        for tool in Tool::ALL.into_iter().chain(Tool::OBJECTIVE) {
            if tool != Tool::SharedMemory {
                total += serde_json::to_string(&tool.spec())?.len();
            }
        }
        assert!(total < 2900, "{total} characters");
        let mut web = 0;
        for tool in Tool::WEB {
            web += serde_json::to_string(&tool.spec())?.len();
        }
        assert!(web < 500, "{web} characters");
        let mut edit = 0;
        for tool in Tool::EDIT {
            edit += serde_json::to_string(&tool.spec())?.len();
        }
        assert!(edit < 700, "{edit} characters");
        Ok(())
    }
}
