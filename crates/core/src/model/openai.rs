//! The OpenAI-compatible chat completions API, used for local and remote servers alike.

use super::{
    FinishReason, Message, ModelError, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall,
    Usage,
    transport::{ERROR_CHARS, classify, exchange},
};
use crate::secret::Secret;
use protocol::{Endpoint, ServerKind};
use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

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
    pub(crate) fn appends(&self) -> bool {
        self.endpoint.url().host_str() != Some("api.mistral.ai")
    }

    fn separate_reasoning(&self) -> bool {
        self.endpoint.url().host_str() == Some("generativelanguage.googleapis.com")
    }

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
        let host = self.endpoint.url().host_str();
        // Mistral does not document this field, so it is not sent there.
        if self.streaming && host != Some("api.mistral.ai") {
            body["stream_options"] = json!({ "include_usage": true });
        }
        // With thinking on, DeepSeek wants private reasoning sent back, which Ren never stores.
        if host == Some("api.deepseek.com") {
            body["thinking"] = json!({ "type": "disabled" });
        }
        if self.server == ServerKind::Ollama && (request.terse_json || request.answer_directly) {
            body["reasoning_effort"] = json!("none");
        }
        if self.server == ServerKind::Ollama && request.terse_json {
            body["response_format"] = json!({ "type": "json_object" });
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
        let mut stream = Stream {
            separate_reasoning: self.separate_reasoning(),
            ..Stream::default()
        };
        let streaming = self.streaming;
        let body = exchange(call, &self.endpoint, self.key.as_ref(), |line| {
            draft("");
            if streaming {
                stream.line(line, draft)?;
            }
            Ok(())
        })
        .await?;
        if streaming {
            stream.finish()
        } else {
            let response = parse_complete(&body, self.separate_reasoning())?;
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
        let response = self.send(request, draft).await?;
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
                let mut wire = json!({ "id": call.id, "type": "function",
                        "function": { "name": call.name, "arguments": arguments } });
                if let Some(extra) = &call.extra {
                    wire["extra_content"] = extra.clone();
                }
                wire
            })
            .collect();
    }
    if let (Role::Tool, Some(id)) = (message.role, &message.tool_call_id) {
        wire["tool_call_id"] = json!(id);
    }
    wire
}

#[derive(Deserialize)]
struct WireUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptDetails>,
    #[serde(default)]
    prompt_cache_hit_tokens: Option<u64>,
    #[serde(default)]
    completion_tokens_details: Option<CompletionDetails>,
}

#[derive(Deserialize)]
struct PromptDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct CompletionDetails {
    #[serde(default)]
    reasoning_tokens: Option<u64>,
}

impl WireUsage {
    fn normalize(self, separate_reasoning: bool) -> Usage {
        let reasoning = self
            .completion_tokens_details
            .and_then(|details| details.reasoning_tokens);
        let extra = if separate_reasoning {
            reasoning.unwrap_or(0)
        } else {
            0
        };
        Usage {
            input_tokens: self.prompt_tokens,
            output_tokens: self.completion_tokens + extra,
            cached_input_tokens: self
                .prompt_tokens_details
                .and_then(|details| details.cached_tokens)
                .or(self.prompt_cache_hit_tokens),
            cache_write_tokens: None,
            reasoning_tokens: reasoning,
            unreported: false,
        }
    }
}

#[derive(Deserialize)]
struct Chunk {
    model: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    usage: Option<Value>,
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
    refusal: Option<Value>,
    tool_calls: Option<Vec<CallDelta>>,
}

#[derive(Deserialize)]
struct CallDelta {
    index: Option<usize>,
    id: Option<String>,
    function: Option<FunctionDelta>,
    /// Provider data, such as Gemini's thought signature, that must be echoed back.
    extra_content: Option<Value>,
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
    extra: Option<Value>,
}

/// Assembles a response from fragments. Calls are exposed only once complete.
#[derive(Default)]
struct Stream {
    content: String,
    calls: BTreeMap<usize, PartialCall>,
    refusal: String,
    finish: Option<String>,
    usage: Option<Usage>,
    model: Option<String>,
    separate_reasoning: bool,
    answering: bool,
}

const THINK: &str = "<think>";
const THOUGHT: &str = "</think>";
const LONE_THOUGHT: &str = "\n</think>\n";

fn tool_name(mut name: String) -> String {
    if let Some(marker) = name.find("<|") {
        name.truncate(marker);
    }
    name
}

impl Stream {
    fn text(&mut self, text: &str, draft: &(dyn Fn(&str) + Send + Sync)) {
        self.content.push_str(text);
        if self.answering {
            return draft(text);
        }
        let start = self.content.trim_start();
        if start.starts_with(THINK) {
            let Some((_, answer)) = start.split_once(THOUGHT) else {
                return;
            };
            self.content = answer.trim_start().to_owned();
        } else if THINK.starts_with(start) {
            return;
        }
        self.answering = true;
        if !self.content.is_empty() {
            draft(&self.content);
        }
    }

    fn line(&mut self, line: &str, draft: &(dyn Fn(&str) + Send + Sync)) -> Result<(), ModelError> {
        if line.starts_with('<') {
            return Err(ModelError::Interrupted(
                "the model server sent a web page".to_owned(),
            ));
        }
        let Some(data) = line.trim_end().strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data == "[DONE]" {
            return Ok(());
        }
        let chunk: Chunk = serde_json::from_str(data).map_err(|_| {
            ModelError::Interrupted("the model server sent an unreadable chunk".to_owned())
        })?;
        self.chunk(chunk, draft)
    }

    fn chunk(
        &mut self,
        chunk: Chunk,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<(), ModelError> {
        if let Some(error) = chunk.error {
            let text: String = error.to_string().chars().take(ERROR_CHARS).collect();
            let begun = !self.content.is_empty() || !self.calls.is_empty();
            return Err(
                match classify(StatusCode::INTERNAL_SERVER_ERROR, &text, None) {
                    ModelError::Transient { message, .. } if begun => {
                        ModelError::Interrupted(message)
                    }
                    other => other,
                },
            );
        }
        self.model = chunk.model.or(self.model.take());
        if let Some(usage) = chunk
            .usage
            .and_then(|usage| serde_json::from_value::<WireUsage>(usage).ok())
        {
            self.usage = Some(usage.normalize(self.separate_reasoning));
        }
        // Reasoning fields are deliberately ignored: private reasoning is never shown or stored.
        for choice in chunk.choices.into_iter().take(1) {
            if let Some(text) = choice.delta.refusal.as_ref().and_then(Value::as_str) {
                self.refusal.push_str(text);
            }
            if let Some(text) = choice.delta.content.filter(|text| !text.is_empty()) {
                self.text(&text, draft);
            }
            for (position, delta) in choice.delta.tool_calls.into_iter().flatten().enumerate() {
                let call = self
                    .calls
                    .entry(delta.index.unwrap_or(position))
                    .or_default();
                if let Some(id) = delta.id {
                    call.id = id;
                }
                call.extra = delta.extra_content.or(call.extra.take());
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

    fn finish(mut self) -> Result<ModelResponse, ModelError> {
        if !self.answering
            && let Some(unclosed) = self.content.trim_start().strip_prefix(THINK)
        {
            let whole = self.finish.as_deref() == Some("stop") && self.calls.is_empty();
            self.content = match unclosed.split_once("\n\n") {
                _ if !whole => String::new(),
                Some((_, answer)) if !answer.trim().is_empty() => answer.trim().to_owned(),
                _ => unclosed.trim().to_owned(),
            };
        }
        if let Some((thought, answer)) = self.content.split_once(LONE_THOUGHT)
            && !thought.contains(THINK)
        {
            self.content = answer.trim_start().to_owned();
        }
        let finish = match self.finish.as_deref() {
            None => {
                return Err(ModelError::Interrupted(
                    "the response stream was interrupted".to_owned(),
                ));
            }
            Some("length") => FinishReason::Length,
            Some("content_filter") => {
                return Err(ModelError::Terminal(
                    "the server's content filter stopped the response".to_owned(),
                ));
            }
            Some(_) if self.calls.is_empty() => FinishReason::Stop,
            Some(_) => FinishReason::ToolCalls,
        };
        if !self.refusal.is_empty() {
            return Err(declined(&self.refusal));
        }
        let tool_calls = self
            .calls
            .into_iter()
            .map(|(index, call)| ToolCall {
                id: if call.id.is_empty() {
                    format!("call_{index}")
                } else {
                    call.id
                },
                name: tool_name(call.name),
                arguments: serde_json::from_str(&call.arguments)
                    .unwrap_or(Value::String(call.arguments)),
                origin: None,
                extra: call.extra,
            })
            .collect();
        Ok(ModelResponse {
            content: self.content,
            tool_calls,
            finish_reason: finish,
            usage: self.usage.unwrap_or(Usage::UNREPORTED),
            model: self.model,
        })
    }
}

pub(super) fn declined(said: &str) -> ModelError {
    let said: String = said.chars().take(ERROR_CHARS).collect();
    ModelError::Terminal(format!("the model declined this request: {said}"))
}

fn parse_complete(body: &[u8], separate_reasoning: bool) -> Result<ModelResponse, ModelError> {
    let chunk: Chunk = serde_json::from_slice(body).map_err(|_| {
        ModelError::Interrupted("the model server sent an unreadable response".to_owned())
    })?;
    let mut stream = Stream {
        separate_reasoning,
        ..Stream::default()
    };
    stream.chunk(chunk, &|_| {})?;
    stream.finish.get_or_insert_with(|| "stop".to_owned());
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
    fn reasoning_written_into_the_answer_is_neither_shown_nor_kept() -> Result<(), ModelError> {
        let shown = std::sync::Mutex::new(String::new());
        let draft = |text: &str| {
            if let Ok(mut all) = shown.lock() {
                all.push_str(text);
            }
        };
        let read = |parts: &[&str], finish: &str| {
            let mut stream = Stream::default();
            for part in parts {
                let chunk = json!({ "choices": [{ "delta": { "content": part } }] });
                stream.line(&format!("data: {chunk}"), &draft)?;
            }
            let end = json!({ "choices": [{ "delta": {}, "finish_reason": finish }] });
            stream.line(&format!("data: {end}"), &draft)?;
            Ok::<_, ModelError>(stream.finish()?.content)
        };
        let parts = ["\n<th", "ink>secret pl", "an</thi", "nk>\n\nThe ", "answer"];
        assert_eq!(read(&parts, "stop")?, "The answer");
        assert_eq!(
            shown.lock().map(|s| s.clone()).unwrap_or_default(),
            "The answer"
        );
        assert_eq!(read(&["<think>never closed"], "length")?, "");
        assert_eq!(
            read(&["<think>I have it all.\n\nThe ", "answer"], "stop")?,
            "The answer"
        );
        assert_eq!(read(&["<think>only this"], "stop")?, "only this");
        assert_eq!(read(&["a <think> tag"], "stop")?, "a <think> tag");
        assert_eq!(read(&["never opened\n</think>\n\nyes"], "stop")?, "yes");
        assert_eq!(
            read(&["close with `</think>`"], "stop")?,
            "close with `</think>`"
        );
        assert_eq!(read(&["<"], "stop")?, "<");
        Ok(())
    }

    #[test]
    fn only_ollama_is_asked_for_a_terse_json_reply() -> Result<(), Box<dyn std::error::Error>> {
        let body = |server, terse_json| -> Result<Value, Box<dyn std::error::Error>> {
            let model = OpenAiModel {
                client: Client::new(),
                endpoint: Endpoint::try_from("http://127.0.0.1:1/v1".to_owned())?,
                name: "m".to_owned(),
                key: None,
                streaming: false,
                server,
                keep_alive_secs: None,
            };
            Ok(model.body(&ModelRequest {
                messages: Vec::new(),
                tools: Vec::new(),
                max_output_tokens: 1,
                terse_json,
                answer_directly: !terse_json,
            }))
        };
        let ollama = body(ServerKind::Ollama, true)?;
        assert_eq!(ollama["reasoning_effort"], "none");
        assert_eq!(ollama["response_format"]["type"], "json_object");
        // Nothing unverified is sent to other servers.
        let retried = body(ServerKind::Ollama, false)?;
        assert_eq!(retried["reasoning_effort"], "none");
        assert!(retried["response_format"].is_null());
        let other = body(ServerKind::LmStudio, true)?;
        assert!(other["reasoning_effort"].is_null() && other["response_format"].is_null());
        Ok(())
    }

    #[test]
    fn a_format_marker_is_not_part_of_a_tool_name() {
        assert_eq!(
            tool_name("progress<|channel|>commentary".into()),
            "progress"
        );
        assert_eq!(tool_name("read_file".into()), "read_file");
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
        assert!(matches!(feed(&[partial]), Err(ModelError::Interrupted(_))));
        let stopped = r#"data: {"error":{"message":"host stopped before the answer finished"}}"#;
        assert!(matches!(
            feed(&[partial, stopped]),
            Err(ModelError::Interrupted(_))
        ));
        assert!(matches!(
            feed(&[stopped]),
            Err(ModelError::Transient { .. })
        ));
        assert!(matches!(
            feed(&["data: {oops"]),
            Err(ModelError::Interrupted(_))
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
    fn opaque_provider_data_is_echoed_with_its_call() -> Result<(), ModelError> {
        let response = feed(&[
            r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"a","function":{"name":"x","arguments":"{}"},"extra_content":{"google":{"thought_signature":"s"}}}]},"finish_reason":"tool_calls"}]}"#,
        ])?;
        let mut message = Message::new(Role::Assistant, "");
        message.tool_calls = response.tool_calls;
        let wire = wire_message(&message);
        assert_eq!(
            wire["tool_calls"][0]["extra_content"]["google"]["thought_signature"],
            "s"
        );
        Ok(())
    }

    #[test]
    fn usage_keeps_each_providers_meaning_and_says_when_none_came()
    -> Result<(), Box<dyn std::error::Error>> {
        let finished = r#"data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#;
        let usage = |json: &str| format!(r#"data: {{"choices":[],"usage":{json}}}"#);
        let openai = usage(
            r#"{"prompt_tokens":100,"completion_tokens":40,"prompt_tokens_details":{"cached_tokens":80},"completion_tokens_details":{"reasoning_tokens":30}}"#,
        );
        let response = feed(&[finished, &openai])?;
        assert_eq!(
            (response.usage.input_tokens, response.usage.output_tokens),
            (100, 40)
        );
        assert_eq!(response.usage.cached_input_tokens, Some(80));
        assert_eq!(response.usage.reasoning_tokens, Some(30));
        assert!(!response.usage.unreported);

        let deepseek =
            usage(r#"{"prompt_tokens":50,"completion_tokens":5,"prompt_cache_hit_tokens":20}"#);
        assert_eq!(
            feed(&[finished, &deepseek])?.usage.cached_input_tokens,
            Some(20)
        );

        let silent = feed(&[finished])?;
        assert!(silent.usage.unreported);
        for odd in [
            r#"{"prompt_tokens":-5}"#,
            r#"{"prompt_tokens":"many"}"#,
            "7",
        ] {
            assert!(feed(&[finished, &usage(odd)])?.usage.unreported, "{odd}");
        }
        assert_eq!(silent.usage.input_tokens, 0);

        let mut gemini = Stream {
            separate_reasoning: true,
            ..Stream::default()
        };
        for line in [
            finished,
            &usage(
                r#"{"prompt_tokens":10,"completion_tokens":5,"completion_tokens_details":{"reasoning_tokens":7}}"#,
            ),
        ] {
            gemini.line(line, &|_| {})?;
        }
        assert_eq!(gemini.finish()?.usage.output_tokens, 12);
        Ok(())
    }

    #[test]
    fn a_web_page_sent_instead_of_a_stream_is_called_one() {
        let said = feed(&["<!DOCTYPE html>", "<html>sign in to the network</html>"])
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(said.contains("web page"), "{said}");
    }

    #[test]
    fn a_refusal_fails_the_task_and_says_what_the_model_said() {
        let streamed = feed(&[
            r#"data: {"choices":[{"delta":{"content":null,"refusal":"I will not "}}]}"#,
            r#"data: {"choices":[{"delta":{"refusal":"do that."},"finish_reason":"stop"}]}"#,
        ]);
        let whole = parse_complete(
            br#"{"choices":[{"message":{"content":null,"refusal":"I will not do that."},"finish_reason":"stop"}]}"#,
            false,
        );
        for reply in [streamed, whole] {
            assert!(
                matches!(&reply, Err(ModelError::Terminal(said)) if said.ends_with("I will not do that.")),
                "{reply:?}"
            );
        }
    }

    #[test]
    fn a_whole_reply_without_a_finish_reason_or_with_an_odd_refusal_is_read()
    -> Result<(), ModelError> {
        let empty = parse_complete(br#"{"choices":[]}"#, false)?;
        assert_eq!(empty.content, "");
        let odd = parse_complete(
            br#"{"choices":[{"message":{"content":"fine","refusal":false},"finish_reason":null}]}"#,
            false,
        )?;
        assert_eq!(odd.content, "fine");
        Ok(())
    }
}
