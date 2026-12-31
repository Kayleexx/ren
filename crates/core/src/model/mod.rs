//! Provider-neutral model types and the providers.

mod anthropic;
pub(crate) mod app;
pub(crate) mod catalog;
mod claude_code;
pub mod local;
mod mock;
mod openai;
pub(crate) mod remote;
mod responses;
mod transport;

pub use anthropic::AnthropicModel;
pub(crate) use app::{clear as clear_app_folders, list as list_app};
pub use claude_code::ClaudeCodeModel;
pub use mock::{MockModel, MockScriptError};
pub use openai::OpenAiModel;
pub use protocol::Role;
use protocol::{HostedProvider, ModelSettings};
pub use responses::ChatGptModel;
pub use transport::KEY_REJECTED;

use serde::{Deserialize, Serialize};
use std::{future::Future, time::Duration};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    /// Tools an assistant turn requested.
    pub tool_calls: Vec<ToolCall>,
    /// The call a tool message answers.
    pub tool_call_id: Option<String>,
}

impl Message {
    pub fn new(role: Role, content: impl Into<String>) -> Self {
        Self {
            role,
            content: content.into(),
            tool_calls: Vec::new(),
            tool_call_id: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    pub parameters: serde_json::Value,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ModelRequest {
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_output_tokens: u32,
    /// One JSON object without extended thinking, where the server is known to accept that.
    pub terse_json: bool,
    pub answer_directly: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// Anything but an object is rejected by tool validation.
    pub arguments: serde_json::Value,
    /// The model that asked, so another model is never sent its tool traffic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    /// Opaque data the same provider requires back. Never shown, never sent elsewhere.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra: Option<serde_json::Value>,
}

impl ToolCall {
    /// A short, single-line description for people.
    pub fn summary(&self) -> String {
        described(&self.name, self.arguments.clone())
    }
}

pub(crate) fn described(name: &str, mut arguments: serde_json::Value) -> String {
    let sent = matches!(name, "web_search" | "web_fetch" | "run_command");
    if !sent && let Some(fields) = arguments.as_object_mut() {
        for value in fields.values_mut() {
            if let serde_json::Value::String(text) = value
                && text.chars().count() > 60
            {
                *text = text.chars().take(59).chain(['…']).collect();
            }
        }
    }
    format!("{name} {arguments}")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishReason {
    Stop,
    ToolCalls,
    Length,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unreported: bool,
}

impl Usage {
    pub const UNREPORTED: Self = Self {
        input_tokens: 0,
        output_tokens: 0,
        cached_input_tokens: None,
        cache_write_tokens: None,
        reasoning_tokens: None,
        unreported: true,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelResponse {
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tool_calls: Vec<ToolCall>,
    pub finish_reason: FinishReason,
    #[serde(default)]
    pub usage: Usage,
    /// The model the server says answered.
    #[serde(default)]
    pub model: Option<String>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("{message}")]
    Transient {
        message: String,
        retry_after: Option<Duration>,
    },
    #[error("{0}")]
    Terminal(String),
    #[error("the request does not fit the model's context window: {0}")]
    ContextOverflow(String),
    #[error("{0}")]
    Interrupted(String),
    #[error("{0}")]
    CutOff(String),
    #[error("the model returned an empty response")]
    Empty,
}

impl ModelError {
    pub fn transient(message: impl Into<String>) -> Self {
        Self::Transient {
            message: message.into(),
            retry_after: None,
        }
    }

    pub fn retryable(&self) -> bool {
        matches!(self, Self::Transient { .. } | Self::Interrupted(_))
    }
}

pub trait ModelProvider: Send + Sync {
    /// Produces one response, passing provisional text to `draft` as it arrives.
    fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> impl Future<Output = Result<ModelResponse, ModelError>> + Send;
}

#[derive(Debug)]
pub enum Provider {
    Mock(MockModel),
    OpenAi(OpenAiModel),
    Anthropic(AnthropicModel),
    ChatGpt(ChatGptModel),
    ClaudeCode(ClaudeCodeModel),
}

impl Provider {
    pub(crate) fn appends(&self) -> bool {
        match self {
            Self::OpenAi(model) => model.appends(),
            Self::Mock(_) | Self::Anthropic(_) | Self::ChatGpt(_) | Self::ClaudeCode(_) => true,
        }
    }
}

impl ModelProvider for Provider {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        match self {
            Self::Mock(model) => model.generate(request, draft).await,
            Self::OpenAi(model) => model.generate(request, draft).await,
            Self::Anthropic(model) => model.generate(request, draft).await,
            Self::ChatGpt(model) => model.generate(request, draft).await,
            Self::ClaudeCode(model) => model.generate(request, draft).await,
        }
    }
}

pub async fn check(settings: &ModelSettings) -> Result<(), String> {
    let ModelSettings::OpenaiCompatible {
        name,
        endpoint,
        api_key_env,
        stored_key,
        server,
        ..
    } = settings
    else {
        return Ok(());
    };
    if settings.uses_plan() {
        return Err("a ChatGPT plan is checked by the running daemon".to_owned());
    }
    if let Some(app) = settings.app() {
        return Err(format!("{app} is checked by the running daemon"));
    }
    let provider = HostedProvider {
        endpoint: endpoint.clone(),
        server: *server,
        api_key_env: api_key_env.clone(),
        stored_key: *stored_key,
    };
    let key = crate::agent::key_for(settings).await?;
    let client = local::client().map_err(|error| error.to_string())?;
    let wait = std::time::Duration::from_secs(5);
    let asked = remote::serves(&client, &provider, key.as_ref(), name.as_str());
    match tokio::time::timeout(wait, asked)
        .await
        .map_err(|_| format!("{} did not answer in 5 seconds", endpoint.url()))?
    {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!(
            "{} does not list {}; open `ren` and type /model",
            endpoint.url(),
            name.as_str()
        )),
        Err(error) => Err(format!(
            "{error}; start the model server, or open `ren` and type /model"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_argument_is_clipped_without_breaking_the_rest() {
        let call = ToolCall {
            id: "1".to_owned(),
            name: "delegate".to_owned(),
            arguments: serde_json::json!({"task": "x".repeat(500), "agent": "sora"}),
            origin: None,
            extra: None,
        };
        let summary = call.summary();
        let arguments = summary.split_once(' ').map_or("", |(_, rest)| rest);
        let read: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
        assert_eq!(read["agent"], "sora");
        assert!(arguments.chars().count() < 120);
    }
}
