//! A scripted model: the same script and requests always produce the same replies.

use super::{ModelError, ModelProvider, ModelRequest, ModelResponse};
use serde::Deserialize;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    /// Fails the call unless the last message contains this text.
    expect: Option<String>,
    reply: Reply,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Reply {
    Response(ModelResponse),
    TransientError(String),
    TerminalError(String),
}

#[derive(Debug, thiserror::Error)]
#[error("invalid mock model script: {0}")]
pub struct MockScriptError(#[from] serde_json::Error);

#[derive(Debug)]
pub struct MockModel {
    steps: Vec<Step>,
    next: AtomicUsize,
}

impl MockModel {
    pub fn from_json(script: &str) -> Result<Self, MockScriptError> {
        Ok(Self {
            steps: serde_json::from_str(script)?,
            next: AtomicUsize::new(0),
        })
    }

    fn reply(&self, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
        let index = self.next.fetch_add(1, Ordering::SeqCst);
        let step = self.steps.get(index).ok_or_else(|| {
            ModelError::Terminal(format!("mock script has no step {}", index + 1))
        })?;
        if let Some(expected) = &step.expect
            && !request
                .messages
                .last()
                .is_some_and(|message| message.content.contains(expected))
        {
            return Err(ModelError::Terminal(format!(
                "mock step {} expected a message containing {expected:?}",
                index + 1
            )));
        }
        match &step.reply {
            Reply::Response(response) => Ok(response.clone()),
            Reply::TransientError(message) => Err(ModelError::Transient(message.clone())),
            Reply::TerminalError(message) => Err(ModelError::Terminal(message.clone())),
        }
    }
}

impl ModelProvider for MockModel {
    async fn generate(&self, request: ModelRequest) -> Result<ModelResponse, ModelError> {
        self.reply(&request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{FinishReason, Message, Role};

    const FIXTURE: &str = include_str!("../../../../fixtures/mock/read-document.json");

    fn ask(text: &str) -> ModelRequest {
        ModelRequest {
            messages: vec![Message {
                role: Role::User,
                content: text.into(),
            }],
        }
    }

    #[tokio::test]
    async fn fixture_replays_in_order_then_fails() -> Result<(), Box<dyn std::error::Error>> {
        let model = MockModel::from_json(FIXTURE)?;
        assert!(matches!(
            model.generate(ask("Which database?")).await,
            Err(ModelError::Transient(_))
        ));
        let call = model.generate(ask("Which database?")).await?;
        assert_eq!(call.finish_reason, FinishReason::ToolCalls);
        let answer = model.generate(ask("The project uses SQLite.")).await?;
        assert_eq!(answer.content, "It uses SQLite.");
        assert!(matches!(
            model.generate(ask("more")).await,
            Err(ModelError::Terminal(_))
        ));
        Ok(())
    }

    #[tokio::test]
    async fn unexpected_input_and_bad_scripts_fail() -> Result<(), Box<dyn std::error::Error>> {
        let model = MockModel::from_json(
            r#"[{"expect":"alpha","reply":{"response":{"finish_reason":"stop"}}}]"#,
        )?;
        assert!(model.generate(ask("beta")).await.is_err());
        assert!(MockModel::from_json(r#"[{"replly":{}}]"#).is_err());
        Ok(())
    }
}
