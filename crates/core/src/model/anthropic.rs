//! Anthropic's Messages API, which differs enough from chat completions to need its own adapter.

use super::{
    FinishReason, ModelError, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall, Usage,
    transport::exchange,
};
use crate::secret::Secret;
use protocol::Endpoint;
use reqwest::{Client, RequestBuilder, header};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) const VERSION: &str = "2026-10-21";

#[derive(Debug)]
pub struct AnthropicModel {
    pub client: Client,
    pub endpoint: Endpoint,
    pub name: String,
    pub key: Option<Secret>,
}

/// Adds the headers every request to this API needs.
pub(super) fn authorize(call: RequestBuilder, key: Option<&Secret>) -> RequestBuilder {
    let call = call.header("anthropic-version", VERSION);
    match key {
        Some(key) => call.header("x-api-key", key.expose()),
        None => call,
    }
}

fn mark_cached(message: &mut Value) {
    if let Some(text) = message["content"].as_str() {
        message["content"] = json!([{ "type": "text", "text": text }]);
    }
    if let Some(block) = message["content"]
        .as_array_mut()
        .and_then(|blocks| blocks.last_mut())
    {
        block["cache_control"] = json!({ "type": "ephemeral" });
    }
}

impl AnthropicModel {
    fn body(&self, request: &ModelRequest, thinking: bool) -> Value {
        let mut system = String::new();
        let mut messages: Vec<Value> = Vec::new();
        for message in &request.messages {
            match message.role {
                Role::System => system.push_str(&message.content),
                Role::User => {
                    messages.push(json!({ "role": "user", "content": message.content }));
                }
                Role::Assistant => {
                    let mut blocks: Vec<Value> = Vec::new();
                    // Thinking blocks lead their turn and go back exactly as received.
                    if thinking {
                        blocks.extend(
                            message
                                .tool_calls
                                .iter()
                                .filter_map(|call| call.extra.as_ref()?["thinking"].as_array())
                                .flatten()
                                .cloned(),
                        );
                    }
                    if !message.content.is_empty() {
                        blocks.push(json!({ "type": "text", "text": message.content }));
                    }
                    blocks.extend(message.tool_calls.iter().map(|call| {
                        let input = if call.arguments.is_object() {
                            call.arguments.clone()
                        } else {
                            json!({})
                        };
                        json!({ "type": "tool_use", "id": call.id, "name": call.name,
                                "input": input })
                    }));
                    if !blocks.is_empty() {
                        messages.push(json!({ "role": "assistant", "content": blocks }));
                    }
                }
                Role::Tool => {
                    let result = json!({ "type": "tool_result",
                        "tool_use_id": message.tool_call_id, "content": message.content });
                    // Every result of one turn must arrive in a single user message.
                    match messages
                        .last_mut()
                        .filter(|last| last["content"][0]["type"] == "tool_result")
                        .and_then(|last| last["content"].as_array_mut())
                    {
                        Some(results) => results.push(result),
                        None => messages.push(json!({ "role": "user", "content": [result] })),
                    }
                }
            }
        }
        let stable = messages.len().saturating_sub(2);
        if let Some(message) = messages.get_mut(stable) {
            mark_cached(message);
        }
        let mut body = json!({
            "model": self.name,
            "max_tokens": request.max_output_tokens,
            "system": [{ "type": "text", "text": system, "cache_control": { "type": "ephemeral" } }],
            "messages": messages,
            "stream": true,
        });
        if !request.tools.is_empty() {
            body["tools"] = request
                .tools
                .iter()
                .map(|tool| {
                    json!({ "name": tool.name, "description": tool.description,
                            "input_schema": tool.parameters })
                })
                .collect();
            if let Some(last) = body["tools"]
                .as_array_mut()
                .and_then(|tools| tools.last_mut())
            {
                last["cache_control"] = json!({ "type": "ephemeral" });
            }
        }
        body
    }

    async fn send(
        &self,
        request: &ModelRequest,
        thinking: bool,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        let call = self
            .client
            .post(self.endpoint.join("messages"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(self.body(request, thinking).to_string());
        let mut stream = Stream::default();
        exchange(
            authorize(call, self.key.as_ref()),
            &self.endpoint,
            self.key.as_ref(),
            |line| {
                draft("");
                stream.line(line, draft)
            },
        )
        .await?;
        stream.finish()
    }
}

impl ModelProvider for AnthropicModel {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        match self.send(request, true, draft).await {
            // Trimming old history can unbind a thinking block; the API says to drop it.
            Err(ModelError::Terminal(message))
                if message.contains("signature") && message.contains("thinking") =>
            {
                self.send(request, false, draft).await
            }
            other => other,
        }
    }
}

enum Block {
    Tool {
        id: String,
        name: String,
        input: String,
    },
    Thinking(Value),
}

/// Assembles a response from events. It is complete only once `message_stop` arrives.
#[derive(Default)]
pub(super) struct Stream {
    pub(super) content: String,
    blocks: BTreeMap<u64, Block>,
    stop: Option<String>,
    pub(super) done: bool,
    usage: Usage,
    model: Option<String>,
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

impl Stream {
    fn line(&mut self, line: &str, draft: &(dyn Fn(&str) + Send + Sync)) -> Result<(), ModelError> {
        let Some(data) = line.trim_end().strip_prefix("data:") else {
            return Ok(());
        };
        let event: Value = serde_json::from_str(data.trim())
            .map_err(|_| ModelError::transient("the model server sent an unreadable event"))?;
        self.event(&event, draft)
    }

    pub(super) fn event(
        &mut self,
        event: &Value,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<(), ModelError> {
        let index = event["index"].as_u64().unwrap_or_default();
        match event["type"].as_str().unwrap_or_default() {
            "message_start" => {
                let message = &event["message"];
                self.model = message["model"].as_str().map(str::to_owned);
                // Cached input is still input.
                self.usage.input_tokens = [
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]
                .iter()
                .filter_map(|field| message["usage"][field].as_u64())
                .sum();
                self.usage.cached_input_tokens =
                    message["usage"]["cache_read_input_tokens"].as_u64();
                self.usage.cache_write_tokens =
                    message["usage"]["cache_creation_input_tokens"].as_u64();
                self.usage.unreported = message["usage"]["input_tokens"].as_u64().is_none();
            }
            "content_block_start" => {
                let block = &event["content_block"];
                match block["type"].as_str() {
                    Some("tool_use") => {
                        let tool = Block::Tool {
                            id: text(&block["id"]),
                            name: text(&block["name"]),
                            input: String::new(),
                        };
                        self.blocks.insert(index, tool);
                    }
                    Some("thinking" | "redacted_thinking") => {
                        self.blocks.insert(index, Block::Thinking(block.clone()));
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                match (delta["type"].as_str(), self.blocks.get_mut(&index)) {
                    (Some("text_delta"), _) => {
                        let piece = text(&delta["text"]);
                        draft(&piece);
                        self.content.push_str(&piece);
                    }
                    (Some("input_json_delta"), Some(Block::Tool { input, .. })) => {
                        input.push_str(&text(&delta["partial_json"]));
                    }
                    (
                        Some(kind @ ("thinking_delta" | "signature_delta")),
                        Some(Block::Thinking(b)),
                    ) => {
                        let field = kind.trim_end_matches("_delta");
                        b[field] = Value::String(text(&b[field]) + &text(&delta[field]));
                    }
                    _ => {}
                }
            }
            "message_delta" => {
                self.stop = event["delta"]["stop_reason"]
                    .as_str()
                    .map(str::to_owned)
                    .or(self.stop.take());
                if let Some(output) = event["usage"]["output_tokens"].as_u64() {
                    self.usage.output_tokens = output;
                }
            }
            "message_stop" => self.done = true,
            "error" => {
                let message = format!(
                    "{}: {}",
                    text(&event["error"]["type"]),
                    text(&event["error"]["message"])
                );
                return Err(ModelError::Interrupted(message));
            }
            _ => {}
        }
        Ok(())
    }

    pub(super) fn finish(self) -> Result<ModelResponse, ModelError> {
        let interrupted =
            || ModelError::Interrupted("the response stream was interrupted".to_owned());
        let stop = self.stop.filter(|_| self.done).ok_or_else(interrupted)?;
        let finish_reason = match stop.as_str() {
            "tool_use" => FinishReason::ToolCalls,
            "max_tokens" => FinishReason::Length,
            "model_context_window_exceeded" => {
                return Err(ModelError::ContextOverflow(stop));
            }
            "refusal" => {
                return Err(ModelError::Terminal(
                    "the model declined this request".to_owned(),
                ));
            }
            _ => FinishReason::Stop,
        };
        let mut thinking = Vec::new();
        let mut tool_calls = Vec::new();
        for block in self.blocks.into_values() {
            match block {
                Block::Thinking(block) => thinking.push(block),
                Block::Tool { id, name, input } => {
                    let arguments = if input.is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(&input).unwrap_or(Value::String(input))
                    };
                    tool_calls.push(ToolCall {
                        id,
                        name,
                        arguments,
                        origin: None,
                        extra: None,
                    });
                }
            }
        }
        // Kept with the first call: only a tool loop needs them back.
        if let (Some(first), false) = (tool_calls.first_mut(), thinking.is_empty()) {
            first.extra = Some(json!({ "thinking": thinking }));
        }
        Ok(ModelResponse {
            content: self.content,
            tool_calls,
            finish_reason,
            usage: self.usage,
            model: self.model,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Message, ToolSpec};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn feed(events: &[Value]) -> Result<ModelResponse, ModelError> {
        let mut stream = Stream::default();
        for event in events {
            stream.line(&format!("data: {event}"), &|_| {})?;
        }
        stream.finish()
    }

    fn tool_turn() -> Vec<Value> {
        vec![
            json!({"type":"message_start","message":{"model":"m","usage":{"input_tokens":5,"cache_read_input_tokens":2,"cache_creation_input_tokens":3}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_1","name":"read_file","input":{}}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"x\"}"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":9}}),
            json!({"type":"message_stop"}),
        ]
    }

    #[test]
    fn a_tool_turn_is_assembled_and_replayed_in_the_api_shape() -> TestResult {
        let response = feed(&tool_turn())?;
        assert_eq!(response.finish_reason, FinishReason::ToolCalls);
        assert_eq!(response.tool_calls[0].arguments, json!({ "path": "x" }));
        assert_eq!(response.usage.input_tokens, 10);
        assert_eq!(response.usage.cached_input_tokens, Some(2));
        assert_eq!(response.usage.cache_write_tokens, Some(3));

        let mut turn = Message::new(Role::Assistant, "");
        turn.tool_calls = response.tool_calls;
        let mut result = Message::new(Role::Tool, "contents");
        result.tool_call_id = Some("toolu_1".to_owned());
        let model = AnthropicModel {
            client: Client::new(),
            endpoint: Endpoint::try_from("https://api.anthropic.com/v1".to_owned())?,
            name: "m".to_owned(),
            key: None,
        };
        let request = ModelRequest {
            messages: vec![
                Message::new(Role::System, "rules"),
                Message::new(Role::User, "read x"),
                turn,
                result.clone(),
                result,
            ],
            tools: vec![ToolSpec {
                name: "read_file",
                description: "reads",
                parameters: json!({ "type": "object" }),
            }],
            max_output_tokens: 100,
            terse_json: false,
            answer_directly: false,
        };
        let body = model.body(&request, true);
        assert_eq!(body["system"][0]["text"], "rules");
        let ephemeral = json!({ "type": "ephemeral" });
        assert_eq!(body["system"][0]["cache_control"], ephemeral);
        assert_eq!(body["tools"][0]["cache_control"], ephemeral);
        assert_eq!(
            body["messages"][1]["content"][1]["cache_control"],
            ephemeral
        );
        let marked = body.to_string().matches("cache_control").count();
        assert_eq!(marked, 3, "at most four breakpoints are allowed: {body}");
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(3));
        assert_eq!(body["messages"][1]["content"][0]["signature"], "sig");
        assert_eq!(
            body["messages"][2]["content"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(body["tools"][0]["input_schema"]["type"], "object");
        assert!(body.get("temperature").is_none() && body.get("fallbacks").is_none());
        assert_eq!(
            model.body(&request, false)["messages"][1]["content"][0]["type"],
            "tool_use"
        );
        Ok(())
    }

    #[test]
    fn unfinished_refused_and_failed_streams_are_never_answers() {
        let mut cut = tool_turn();
        cut.pop();
        assert!(matches!(feed(&cut), Err(ModelError::Interrupted(_))));
        let refusal = [
            json!({"type":"message_delta","delta":{"stop_reason":"refusal"}}),
            json!({"type":"message_stop"}),
        ];
        assert!(matches!(feed(&refusal), Err(ModelError::Terminal(_))));
        let overloaded = [json!({"type":"error","error":{"type":"overloaded_error"}})];
        assert!(matches!(feed(&overloaded), Err(ModelError::Interrupted(_))));
    }
}
