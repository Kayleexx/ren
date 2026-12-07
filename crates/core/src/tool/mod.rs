//! Registered tools, all pure or read-only. Any other name is never executed.

mod calc;
mod files;

pub use files::Sandbox;

use crate::model::{ToolCall, ToolSpec};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fmt::Write;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tool {
    ListFiles,
    ReadFile,
    SearchFiles,
    Calculate,
    Sha256,
}

impl Tool {
    pub const ALL: [Self; 5] = [
        Self::ListFiles,
        Self::ReadFile,
        Self::SearchFiles,
        Self::Calculate,
        Self::Sha256,
    ];

    pub fn spec(self) -> ToolSpec {
        let path = json!({ "type": "string", "description": "path relative to the workspace" });
        let (name, description, properties, required) = match self {
            Self::ListFiles => (
                "list_files",
                "List a workspace directory.",
                json!({ "path": path }),
                json!([]),
            ),
            Self::ReadFile => (
                "read_file",
                "Read a text file in the workspace.",
                json!({ "path": path,
                        "offset": { "type": "integer", "description": "first line, from 1" },
                        "limit": { "type": "integer", "description": "number of lines" } }),
                json!(["path"]),
            ),
            Self::SearchFiles => (
                "search_files",
                "Find lines containing a literal string.",
                json!({ "query": { "type": "string" }, "path": path }),
                json!(["query"]),
            ),
            Self::Calculate => (
                "calculate",
                "Evaluate arithmetic with + - * / % ^ and parentheses.",
                json!({ "expression": { "type": "string" } }),
                json!(["expression"]),
            ),
            Self::Sha256 => (
                "sha256",
                "SHA-256 of a text.",
                json!({ "text": { "type": "string" } }),
                json!(["text"]),
            ),
        };
        ToolSpec {
            name,
            description,
            parameters: json!({ "type": "object", "properties": properties,
                                "required": required, "additionalProperties": false }),
        }
    }

    pub fn named(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|tool| tool.spec().name == name)
    }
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
        let known: Vec<&str> = Tool::ALL.iter().map(|tool| tool.spec().name).collect();
        return Err(format!(
            "unknown tool `{}`; available: {}",
            call.name,
            known.join(", ")
        ));
    };
    let mut output = match tool {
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
