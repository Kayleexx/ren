//! The OpenAI-compatible chat completions API, used for local and remote servers alike.

use super::{
    FinishReason, Message, ModelError, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall,
    Usage,
};
use crate::secret::{Secret, redact};
use protocol::{Endpoint, ServerKind};
use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, time::Duration};

/// Bounds a runaway or hostile server.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const ERROR_CHARS: usize = 400;

#[derive(Debug)]
pub struct OpenAiModel {
    pub client: Client,
    pub endpoint: Endpoint,
    pub name: String,
    pub key: Option<Secret>,
    pub streaming: bool,
    pub server: ServerKind,
    pub keep_alive_secs: Option<u32>,
}

impl OpenAiModel {
    fn body(&self, request: &ModelRequest) -> Value {
        let mut body = json!({
            "model": self.name,
            "messages": request.messages.iter().map(wire_message).collect::<Vec<_>>(),
            "stream": self.streaming,
        });
        // OpenAI's own API renamed the limit; compatible servers still expect the old name.
        let limit = if self.endpoint.url().host_str() == Some("api.openai.com") {
            "max_completion_tokens"
        } else {
            "max_tokens"
        };
        body[limit] = json!(request.max_output_tokens);
        if self.streaming {
            body["stream_options"] = json!({ "include_usage": true });
        }
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|tool| json!({ "type": "function", "function": tool }))
                .collect();
        }
        if let (ServerKind::LmStudio, Some(seconds)) = (self.server, self.keep_alive_secs) {
            body["ttl"] = json!(seconds);
        }
        body
    }

    fn clean(&self, text: &str) -> String {
        let text: String = text.chars().take(ERROR_CHARS).collect();
        redact(&text, self.key.iter().map(Secret::expose))
    }

    fn unreachable(&self, error: &reqwest::Error) -> ModelError {
        let what = if error.is_timeout() {
            "timed out waiting for"
        } else if error.is_connect() {
            "cannot connect to"
        } else {
            "lost the connection to"
        };
        ModelError::transient(format!(
            "{what} the model server at {}",
            self.endpoint.url()
        ))
    }

    async fn send(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        let mut call = self
            .client
            .post(self.endpoint.join("chat/completions"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(self.body(request).to_string());
        if let Some(key) = &self.key {
            call = call.bearer_auth(key.expose());
        }
        let mut response = call.send().await.map_err(|e| self.unreachable(&e))?;
        let status = response.status();
        let retry_after = response
            .headers()
            .get(header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.parse().ok())
            .map(Duration::from_secs);

        let mut stream = Stream::default();
        let mut buffer = Vec::new();
        let mut received = 0;
        while let Some(chunk) = response.chunk().await.map_err(|e| self.unreachable(&e))? {
            received += chunk.len();
            if received > MAX_RESPONSE_BYTES {
                return Err(ModelError::Terminal(
                    "model response is too large".to_owned(),
                ));
            }
            buffer.extend_from_slice(&chunk);
            if status.is_success() && self.streaming {
                while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                    let line: Vec<u8> = buffer.drain(..=end).collect();
                    stream.line(&String::from_utf8_lossy(&line), draft)?;
                }
            }
        }
        if !status.is_success() {
            let body = String::from_utf8_lossy(&buffer);
            return Err(classify(status, &self.clean(&body), retry_after));
        }
        if self.streaming {
            stream.finish()
        } else {
            let response = parse_complete(&buffer)?;
            draft(&response.content);
            Ok(response)
        }
    }
}

impl ModelProvider for OpenAiModel {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        let response = self
            .send(request, draft)
            .await
            .map_err(|error| match error {
                ModelError::Terminal(message) => ModelError::Terminal(self.clean(&message)),
                other => other,
            })?;
        if let (ServerKind::Ollama, Some(seconds)) = (self.server, self.keep_alive_secs) {
            // Ollama resets retention on each request and only its native API can set it.
            if let Err(error) =
                super::local::ollama_load(&self.client, &self.endpoint, &self.name, Some(seconds))
                    .await
            {
                tracing::warn!(%error, "could not set model retention");
            }
        }
        Ok(response)
    }
}

fn wire_message(message: &Message) -> Value {
    let mut wire = json!({ "role": message.role.as_str(), "content": message.content });
    if !message.tool_calls.is_empty() {
        wire["tool_calls"] = message
            .tool_calls
            .iter()
            .map(|call| {
                // Servers reject history whose arguments are not a JSON object.
                let arguments = if call.arguments.is_object() {
                    call.arguments.to_string()
                } else {
                    "{}".to_owned()
                };
                json!({ "id": call.id, "type": "function",
                        "function": { "name": call.name, "arguments": arguments } })
            })
            .collect();
    }
    if let (Role::Tool, Some(id)) = (message.role, &message.tool_call_id) {
        wire["tool_call_id"] = json!(id);
    }
    wire
}

/// Sorts a failed request into retryable, overflow, or terminal with a next step.
pub(super) fn classify(
    status: StatusCode,
    body: &str,
    retry_after: Option<Duration>,
) -> ModelError {
    let lower = body.to_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    let terminal = |hint: &str| ModelError::Terminal(format!("{hint} (HTTP {status}: {body})"));

    if says(&[
        "out of memory",
        "more system memory",
        "insufficient memory",
        "failed to allocate",
    ]) {
        return terminal("the server lacks memory for this model; choose a smaller one");
    }
    if says(&[
        "context length",
        "context_length",
        "maximum context",
        "context window",
    ]) {
        return ModelError::ContextOverflow(body.to_owned());
    }
    if says(&[
        "does not support tools",
        "tools is not supported",
        "tool use is not supported",
    ]) {
        return terminal("this model cannot use tools; pick another or turn tools off");
    }
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            terminal("the server rejected the credentials; check the API key variable")
        }
        StatusCode::NOT_FOUND => terminal(
            "model or endpoint not found; install or load the model, or run `ren settings`",
        ),
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => ModelError::Transient {
            message: format!("the model server is busy (HTTP {status})"),
            retry_after,
        },
        status if status.is_server_error() => ModelError::Transient {
            message: format!("model server error (HTTP {status}: {body})"),
            retry_after,
        },
        _ => terminal("the server rejected the request"),
    }
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
}

impl From<WireUsage> for Usage {
    fn from(usage: WireUsage) -> Self {
        Self {
            input_tokens: usage.prompt_tokens,
            output_tokens: usage.completion_tokens,
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<WireUsage>,
    error: Option<Value>,
}

#[derive(Deserialize)]
struct Choice {
    /// `delta` when streaming, `message` otherwise.
    #[serde(alias = "message", default)]
    delta: Delta,
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Delta {
    content: Option<String>,
    tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
struct CallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<FunctionDelta>,
}

#[derive(Deserialize)]
struct FunctionDelta {
    name: Option<String>,
    arguments: Option<String>,
}

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

/// Assembles a response from fragments. Calls are exposed only once complete.
#[derive(Default)]
struct Stream {
    content: String,
    calls: BTreeMap<usize, PartialCall>,
    finish: Option<String>,
    usage: Usage,
    model: Option<String>,
}

impl Stream {
    fn line(&mut self, line: &str, draft: &(dyn Fn(&str) + Send + Sync)) -> Result<(), ModelError> {
        let Some(data) = line.trim_end().strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data == "[DONE]" {
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data)
            .map_err(|_| ModelError::transient("the model server sent an unreadable chunk"))?;
        self.chunk(chunk, draft)
    }

    fn chunk(
        &mut self,
        chunk: Chunk,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<(), ModelError> {
        if let Some(error) = chunk.error {
            let text: String = error.to_string().chars().take(ERROR_CHARS).collect();
            return Err(classify(StatusCode::INTERNAL_SERVER_ERROR, &text, None));
        }
        self.model = chunk.model.or(self.model.take());
        if let Some(usage) = chunk.usage {
            self.usage = usage.into();
        }
        // Reasoning fields are deliberately ignored: private reasoning is never shown or stored.
        for choice in chunk.choices.into_iter().take(1) {
            if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
                draft(&text);
                self.content.push_str(&text);
            }
            for (position, delta) in choice.delta.tool_calls.into_iter().flatten().enumerate() {
                let call = self
                    .calls
                    .entry(delta.index.unwrap_or(position))
                    .or_default();
                if let Some(id) = delta.id {
                    call.id = id;
                }
                if let Some(function) = delta.function {
                    call.name.push_str(&function.name.unwrap_or_default());
                    call.arguments
                        .push_str(&function.arguments.unwrap_or_default());
                }
            }
            self.finish = choice.finish_reason.or(self.finish.take());
        }
        Ok(())
    }

    fn finish(self) -> Result<ModelResponse, ModelError> {
        let finish = match self.finish.as_deref() {
            None => return Err(ModelError::transient("the response stream was interrupted")),
            Some("length") => FinishReason::Length,
            Some("content_filter") => {
                return Err(ModelError::Terminal(
                    "the server's content filter stopped the response".to_owned(),
                ));
            }
            Some(_) if self.calls.is_empty() => FinishReason::Stop,
            Some(_) => FinishReason::ToolCalls,
        };
        let tool_calls = self
            .calls
            .into_iter()
            .map(|(index, call)| ToolCall {
                id: if call.id.is_empty() {
                    format!("call_{index}")
                } else {
                    call.id
                },
                name: call.name,
                arguments: serde_json::from_str(&call.arguments)
                    .unwrap_or(Value::String(call.arguments)),
            })
            .collect();
        Ok(ModelResponse {
            content: self.content,
            tool_calls,
            finish_reason: finish,
            usage: self.usage,
            model: self.model,
        })
    }
}

fn parse_complete(body: &[u8]) -> Result<ModelResponse, ModelError> {
    let chunk: Chunk = serde_json::from_slice(body)
        .map_err(|_| ModelError::transient("the model server sent an unreadable response"))?;
    let mut stream = Stream::default();
    stream.chunk(chunk, &|_| {})?;
    stream.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(lines: &[&str]) -> Result<ModelResponse, ModelError> {
        let mut stream = Stream::default();
        for line in lines {
            stream.line(line, &|_| {})?;
        }
        stream.finish()
    }

    #[test]
    fn split_tool_calls_are_assembled() -> Result<(), ModelError> {
        let response = feed(&[
            r#"data: {"model":"m","choices":[{"delta":{"tool_calls":[{"index":0,"id":"a","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"x\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "data: [DONE]",
        ])?;
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.tool_calls.len(), 1);
        assert_eq!(response.tool_calls[0].arguments, json!({ "path": "x" }));
        assert_eq!(response.model.as_deref(), Some("m"));
        Ok(())
    }

    #[test]
    fn interrupted_and_broken_streams_are_never_complete() {
        let partial = r#"data: {"choices":[{"delta":{"content":"half"}}]}"#;
        assert!(matches!(
            feed(&[partial]),
            Err(ModelError::Transient { .. })
        ));
        assert!(matches!(
            feed(&["data: {oops"]),
            Err(ModelError::Transient { .. })
        ));
    }

    #[test]
    fn malformed_arguments_are_preserved_for_validation() -> Result<(), ModelError> {
        let response = feed(&[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"function":{"name":"x","arguments":"{bad"}}]},"finish_reason":"tool_calls"}]}"#,
        ])?;
        assert!(response.tool_calls[0].arguments.is_string());
        assert_eq!(response.tool_calls[0].id, "call_0");
        Ok(())
    }

    #[test]
    fn failures_are_classified() {
        let kind = |status, body| classify(status, body, None);
        assert!(matches!(
            kind(StatusCode::TOO_MANY_REQUESTS, ""),
            ModelError::Transient { .. }
        ));
        assert!(matches!(
            kind(
                StatusCode::INTERNAL_SERVER_ERROR,
                "model requires more system memory"
            ),
            ModelError::Terminal(_)
        ));
        assert!(matches!(
            kind(StatusCode::BAD_REQUEST, "context_length_exceeded"),
            ModelError::ContextOverflow(_)
        ));
        for (status, body) in [
            (StatusCode::NOT_FOUND, "model 'x' not found"),
            (StatusCode::UNAUTHORIZED, ""),
            (StatusCode::BAD_REQUEST, "llama does not support tools"),
        ] {
            assert!(matches!(kind(status, body), ModelError::Terminal(_)));
        }
    }
}
