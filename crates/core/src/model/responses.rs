use super::{
    FinishReason, ModelError, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall, Usage,
    transport::{classify, exchange},
};
use crate::chatgpt::ChatGpt;
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use std::sync::Arc;

const GROUP: &str = "ren";

#[derive(Debug)]
pub struct ChatGptModel {
    pub(crate) client: Client,
    pub(crate) plan: Arc<ChatGpt>,
    pub(crate) name: String,
}

fn body(name: &str, request: &ModelRequest) -> Value {
    let mut instructions = String::new();
    let mut input: Vec<Value> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System => instructions.push_str(&message.content),
            Role::User => input.push(json!({ "role": "user", "content": message.content })),
            Role::Assistant => {
                input.extend(
                    message
                        .tool_calls
                        .iter()
                        .filter_map(|call| call.extra.as_ref()?["reasoning"].as_array())
                        .flatten()
                        .cloned(),
                );
                if !message.content.is_empty() {
                    input.push(json!({ "role": "assistant", "content": message.content }));
                }
                input.extend(message.tool_calls.iter().map(|call| {
                    let arguments = match call.arguments.is_object() {
                        true => call.arguments.to_string(),
                        false => "{}".to_owned(),
                    };
                    json!({ "type": "function_call", "call_id": call.id, "name": call.name,
                            "namespace": GROUP, "arguments": arguments })
                }));
            }
            Role::Tool => input.push(json!({ "type": "function_call_output",
                "call_id": message.tool_call_id, "output": message.content })),
        }
    }
    let mut body = json!({ "model": name, "instructions": instructions, "input": input,
                           "store": false, "stream": true });
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({ "type": "function", "name": tool.name, "description": tool.description,
                        "parameters": tool.parameters, "strict": false })
            })
            .collect();
        body["tools"] = json!([{ "type": "namespace", "name": GROUP,
            "description": "Everything you can do in Ren.", "tools": tools }]);
    }
    body
}

impl ModelProvider for ChatGptModel {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        let token = self.plan.token().await?;
        let call = self
            .client
            .post(self.plan.api().join("responses"))
            .header(header::CONTENT_TYPE, "application/json")
            .bearer_auth(token.expose())
            .body(body(&self.name, request).to_string());
        let mut stream = Stream::default();
        let sent = exchange(call, self.plan.api(), Some(&token), |line| {
            draft("");
            stream.line(line, draft)
        })
        .await;
        match sent {
            Err(ModelError::Terminal(message)) if message.contains("HTTP 401") => {
                self.plan.refused(&token).await;
                Err(ModelError::transient("ChatGPT asked for a new sign-in"))
            }
            Err(error) => Err(error),
            Ok(_) => stream.finish(),
        }
    }
}

#[derive(Default)]
struct Stream {
    refusal: String,
    content: String,
    calls: Vec<ToolCall>,
    reasoning: Vec<Value>,
    end: Option<FinishReason>,
    usage: Option<Usage>,
    model: Option<String>,
}

fn usage(value: &Value) -> Option<Usage> {
    Some(Usage {
        input_tokens: value["input_tokens"].as_u64()?,
        output_tokens: value["output_tokens"].as_u64()?,
        cached_input_tokens: value["input_tokens_details"]["cached_tokens"].as_u64(),
        cache_write_tokens: value["input_tokens_details"]["cache_write_tokens"].as_u64(),
        reasoning_tokens: value["output_tokens_details"]["reasoning_tokens"].as_u64(),
        unreported: false,
    })
}

impl Stream {
    fn line(&mut self, line: &str, draft: &(dyn Fn(&str) + Send + Sync)) -> Result<(), ModelError> {
        let Some(data) = line.trim_end().strip_prefix("data:").map(str::trim) else {
            return Ok(());
        };
        if data == "[DONE]" {
            return Ok(());
        }
        let event: Value = serde_json::from_str(data).map_err(|_| {
            ModelError::Interrupted("the model server sent an unreadable event".to_owned())
        })?;
        let response = &event["response"];
        match event["type"].as_str().unwrap_or_default() {
            "response.refusal.delta" => {
                self.refusal
                    .push_str(event["delta"].as_str().unwrap_or_default());
            }
            "response.output_text.delta" => {
                let text = event["delta"].as_str().unwrap_or_default();
                self.content.push_str(text);
                draft(text);
            }
            "response.output_item.done" => self.item(&event["item"]),
            "response.completed" => self.close(response, None),
            "response.incomplete" => match response["incomplete_details"]["reason"].as_str() {
                Some("max_output_tokens") => self.close(response, Some(FinishReason::Length)),
                Some("content_filter") => {
                    return Err(ModelError::Terminal(
                        "the server's content filter stopped the response".to_owned(),
                    ));
                }
                _ => {
                    return Err(ModelError::Interrupted(
                        "the model stopped before it finished".to_owned(),
                    ));
                }
            },
            "response.failed" => return Err(self.failed(&response["error"])),
            "error" => return Err(self.failed(&event)),
            _ => {}
        }
        Ok(())
    }

    fn item(&mut self, item: &Value) {
        match item["type"].as_str() {
            Some("reasoning") => self.reasoning.push(item.clone()),
            Some("function_call") => {
                let text = |name: &str| item[name].as_str().unwrap_or_default().to_owned();
                let arguments = text("arguments");
                self.calls.push(ToolCall {
                    id: text("call_id"),
                    name: text("name"),
                    arguments: serde_json::from_str(&arguments).unwrap_or(Value::String(arguments)),
                    origin: None,
                    extra: None,
                });
            }
            _ => {}
        }
    }

    fn close(&mut self, response: &Value, end: Option<FinishReason>) {
        self.usage = usage(&response["usage"]);
        self.model = response["model"].as_str().map(str::to_owned);
        self.end = Some(end.unwrap_or(match self.calls.is_empty() {
            true => FinishReason::Stop,
            false => FinishReason::ToolCalls,
        }));
    }

    fn failed(&self, error: &Value) -> ModelError {
        let status = match error["code"].as_str() {
            Some("rate_limit_exceeded") => StatusCode::TOO_MANY_REQUESTS,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = json!({ "error": { "code": error["code"], "message": error["message"] } });
        let begun = !self.content.is_empty() || !self.calls.is_empty();
        match classify(status, &body.to_string(), None) {
            ModelError::Transient { message, .. } if begun => ModelError::Interrupted(message),
            other => other,
        }
    }

    fn finish(mut self) -> Result<ModelResponse, ModelError> {
        let finish_reason = self.end.ok_or_else(|| {
            ModelError::Interrupted("the response stream was interrupted".to_owned())
        })?;
        if !self.refusal.is_empty() {
            return Err(super::openai::declined(&self.refusal));
        }
        if let Some(first) = self.calls.first_mut()
            && !self.reasoning.is_empty()
        {
            first.extra = Some(json!({ "reasoning": self.reasoning }));
        }
        Ok(ModelResponse {
            content: self.content,
            tool_calls: self.calls,
            finish_reason,
            usage: self.usage.unwrap_or(Usage::UNREPORTED),
            model: self.model,
        })
    }
}
