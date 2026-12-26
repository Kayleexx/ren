//! A scripted model. Replies depend only on the request (and per-rule use counts), so a restarted
//! daemon continues a run the same way.

use super::{Message, ModelError, ModelProvider, ModelRequest, ModelResponse, Role, ToolCall};
use serde::Deserialize;
use std::sync::atomic::{AtomicU32, Ordering};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rule {
    /// Only matches when the last message has this role.
    role: Option<Role>,
    /// Only matches when the last message contains this text.
    contains: Option<String>,
    seen: Option<String>,
    /// Stops matching after this many uses.
    times: Option<u32>,
    /// Takes this long to answer, so concurrency and interruption can be driven.
    #[serde(default)]
    delay_ms: u64,
    #[serde(default)]
    word_ms: u64,
    reply: Reply,
    #[serde(skip)]
    used: AtomicU32,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Response(ModelResponse),
    TransientError(String),
    Busy { message: String, retry_after: u64 },
    TerminalError(String),
    ContextOverflow(String),
    Interrupted(String),
}

#[derive(Debug, thiserror::Error)]
#[error("invalid mock model script: {0}")]
pub struct MockScriptError(#[from] serde_json::Error);

#[derive(Debug)]
pub struct MockModel {
    rules: Vec<Rule>,
}

impl MockModel {
    pub fn from_json(script: &str) -> Result<Self, MockScriptError> {
        Ok(Self {
            rules: serde_json::from_str(script)?,
        })
    }
}

impl ModelProvider for MockModel {
    async fn generate(
        &self,
        request: &ModelRequest,
        draft: &(dyn Fn(&str) + Send + Sync),
    ) -> Result<ModelResponse, ModelError> {
        if !results_follow_their_calls(&request.messages) {
            return Err(ModelError::Terminal(
                "a tool result does not follow the call it answers".to_owned(),
            ));
        }
        let last = request.messages.last();
        let rule = self.rules.iter().find(|rule| {
            last.is_some_and(|message| {
                rule.role.is_none_or(|role| role == message.role)
                    && rule
                        .contains
                        .as_ref()
                        .is_none_or(|text| message.content.contains(text))
            }) && rule.seen.as_ref().is_none_or(|text| {
                request
                    .messages
                    .iter()
                    .any(|message| message.content.contains(text))
            }) && rule
                .times
                .is_none_or(|times| rule.used.load(Ordering::SeqCst) < times)
        });
        let Some(rule) = rule else {
            return Err(ModelError::Terminal(
                "the mock script has no reply for this message".to_owned(),
            ));
        };
        rule.used.fetch_add(1, Ordering::SeqCst);
        if rule.delay_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
        }
        match &rule.reply {
            Reply::Response(response) => {
                for word in response.content.split_inclusive(' ') {
                    draft(word);
                    if rule.word_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(rule.word_ms)).await;
                    }
                }
                Ok(response.clone())
            }
            Reply::Busy {
                message,
                retry_after,
            } => Err(ModelError::Transient {
                message: message.clone(),
                retry_after: Some(std::time::Duration::from_secs(*retry_after)),
            }),
            Reply::TransientError(message) => Err(ModelError::transient(message.clone())),
            Reply::TerminalError(message) => Err(ModelError::Terminal(message.clone())),
            Reply::Interrupted(message) => Err(ModelError::Interrupted(message.clone())),
            Reply::ContextOverflow(message) => Err(ModelError::ContextOverflow(message.clone())),
        }
    }
}

fn results_follow_their_calls(messages: &[Message]) -> bool {
    let mut asked: &[ToolCall] = &[];
    messages.iter().all(|message| match message.role {
        Role::Tool => asked
            .iter()
            .any(|call| Some(&call.id) == message.tool_call_id.as_ref()),
        _ => {
            asked = &message.tool_calls;
            true
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FinishReason, Message};
    use std::sync::Mutex;

    const FIXTURE: &str = include_str!("../../../../fixtures/mock/read-document.json");

    fn ask(role: Role, text: &str) -> ModelRequest {
        ModelRequest {
            messages: vec![Message::new(role, text)],
            tools: Vec::new(),
            max_output_tokens: 100,
            terse_json: false,
            answer_directly: false,
        }
    }

    #[tokio::test]
    async fn fixture_requests_a_tool_then_answers_from_its_result()
    -> Result<(), Box<dyn std::error::Error>> {
        let model = MockModel::from_json(FIXTURE)?;
        let streamed = Mutex::new(String::new());
        let draft = |text: &str| {
            if let Ok(mut all) = streamed.lock() {
                all.push_str(text);
            }
        };
        let call = model
            .generate(&ask(Role::User, "Which database?"), &draft)
            .await?;
        assert_eq!(call.finish_reason, FinishReason::ToolCalls);
        let mut asked = Message::new(Role::Assistant, "");
        asked.tool_calls = call.tool_calls.clone();
        let mut result = ask(Role::Tool, "Ren stores state in SQLite.");
        result.messages[0].tool_call_id = asked.tool_calls.first().map(|c| c.id.clone());
        result.messages.insert(0, asked);
        let answer = model.generate(&result, &draft).await?;
        assert_eq!(
            streamed.lock().map(|s| s.clone()).ok(),
            Some(answer.content)
        );
        Ok(())
    }

    #[tokio::test]
    async fn rules_expire_and_unmatched_or_invalid_scripts_fail()
    -> Result<(), Box<dyn std::error::Error>> {
        let model = MockModel::from_json(
            r#"[{"contains":"a","times":1,"reply":{"transient_error":"busy"}}]"#,
        )?;
        let quiet = |_: &str| {};
        let first = model.generate(&ask(Role::User, "a"), &quiet).await;
        assert!(matches!(first, Err(ModelError::Transient { .. })));
        let second = model.generate(&ask(Role::User, "a"), &quiet).await;
        assert!(matches!(second, Err(ModelError::Terminal(_))));
        assert!(MockModel::from_json(r#"[{"replly":{}}]"#).is_err());
        Ok(())
    }
}
