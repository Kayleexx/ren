//! Learns from finished conversations when nothing else wants the machine.

use crate::{
    agent::Inner,
    model::{FinishReason, Message, ModelProvider, ModelRequest, Role},
    resource::Pressure,
    secret::{Secret, redact},
    storage::{Candidate, Database, LearnJob, Published, StorageError},
};
use protocol::MemoryKind;
use serde::Deserialize;
use std::{fmt::Write, sync::Arc, time::Duration};
use tokio::time;

const QUIET: Duration = Duration::from_secs(2);
const PRESSURE_RETRY: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(5 * 60);
const MAX_CANDIDATES: usize = 5;

const INSTRUCTIONS: &str = "You keep long-term notes for an assistant. From the conversation, \
    pick only lasting facts and procedures worth knowing in a later conversation: preferences, \
    decisions, how things are set up, how to do something. Skip greetings, the task itself, \
    guesses and anything secret. Write about the user and their work, never about the assistant \
    or how it replied. Copy names and commands exactly. Most conversations hold nothing worth \
    keeping.\n\
    Reply with JSON only: {\"memories\":[{\"kind\":\"fact\" or \"procedure\",\
    \"content\":\"one self-contained sentence\",\"quote\":\"words copied exactly from a user or \
    tool line that show it\",\"topics\":[\"short-tag\"],\"replaces\":number of a known note this \
    one makes outdated, or null}]}\n\
    Reply {\"memories\":[]} when there is nothing.";

#[derive(Deserialize)]
struct Reply {
    memories: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Item {
    kind: String,
    content: String,
    #[serde(default)]
    quote: String,
    #[serde(default)]
    topics: Vec<String>,
    #[serde(default)]
    replaces: Option<usize>,
}

/// Reads the first JSON object, whatever surrounds it. Malformed entries are skipped.
fn parse(text: &str) -> Result<Vec<Candidate>, String> {
    let start = text.find('{').ok_or("the model did not reply with JSON")?;
    let reply = serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<Reply>()
        .next()
        .ok_or("the model did not reply with JSON")?
        .map_err(|error| format!("unreadable reply: {error}"))?;
    Ok(reply
        .memories
        .into_iter()
        .filter_map(|value| serde_json::from_value::<Item>(value).ok())
        .map(|item| Candidate {
            kind: match item.kind.as_str() {
                "procedure" | "method" => MemoryKind::Method,
                _ => MemoryKind::Fact,
            },
            content: item.content,
            quote: item.quote,
            topics: item
                .topics
                .iter()
                .filter_map(|t| protocol::topic(t))
                .take(protocol::MAX_TOPICS)
                .collect(),
            // Notes are numbered from one for the model.
            replaces: item.replaces.and_then(|n| n.checked_sub(1)),
        })
        .take(MAX_CANDIDATES)
        .collect())
}

fn request(job: &LearnJob) -> ModelRequest {
    let mut text = String::from("Known notes:\n");
    if job.known.is_empty() {
        text.push_str("none\n");
    }
    for (index, known) in job.known.iter().enumerate() {
        // Writing to a String cannot fail.
        let _ = writeln!(text, "{}. {}", index + 1, known.content);
    }
    let _ = write!(text, "\nConversation to learn from:\n{}", job.transcript);
    ModelRequest {
        messages: vec![
            Message::new(Role::System, INSTRUCTIONS),
            Message::new(Role::User, text),
        ],
        tools: Vec::new(),
        max_output_tokens: job.model.token_limits().1,
        terse_json: true,
    }
}

enum Outcome {
    /// Look again once something changes.
    Idle,
    /// A job waits for memory to free up.
    Pressed,
    Worked,
}

impl Inner {
    /// Sleeps until something is committed, then works through waiting jobs.
    pub(crate) async fn learner(self: Arc<Self>) {
        let mut changes = self.store.changes();
        loop {
            // Let a burst of work pass before looking.
            loop {
                tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                    () = time::sleep(QUIET) => break,
                }
            }
            let outcome = tokio::select! {
                () = self.shutdown.cancelled() => return,
                outcome = self.learn_once() => outcome,
            };
            let wait = match outcome {
                Ok(Outcome::Worked) => continue,
                Ok(Outcome::Idle) => None,
                Ok(Outcome::Pressed) => Some(PRESSURE_RETRY),
                Err(error) => {
                    tracing::warn!(%error, "could not learn from a conversation");
                    Some(PRESSURE_RETRY)
                }
            };
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                changed = changes.changed() => if changed.is_err() { return },
                () = time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
            }
        }
    }

    async fn learn_once(&self) -> Result<Outcome, StorageError> {
        if self.store.call(|db| db.has_foreground()).await? {
            return Ok(Outcome::Idle);
        }
        let Some(job) = self.store.call(Database::next_learn_job).await? else {
            return Ok(Outcome::Idle);
        };
        if self.governor.pressure() != Pressure::Normal {
            return Ok(Outcome::Pressed);
        }
        // Nothing may be left to read, for example after forgetting: no model call then.
        let result = if job.transcript.is_empty() {
            Ok(Vec::new())
        } else {
            tokio::select! {
                result = time::timeout(DEADLINE, self.extract(&job)) => {
                    result.unwrap_or_else(|_| Err("learning took too long".to_owned()))
                }
                // The job stays as it was and runs again later.
                () = self.foreground_arrives() => return Ok(Outcome::Idle),
            }
        };
        self.store
            .call(move |db| match result {
                Ok(candidates) => match db.publish_learned(&job, &candidates)? {
                    Published::Done(_) => Ok(()),
                    Published::Stale => db.learn_failed(&job, "the notes changed meanwhile"),
                },
                Err(reason) => db.learn_failed(&job, &reason),
            })
            .await?;
        Ok(Outcome::Worked)
    }

    async fn foreground_arrives(&self) {
        let mut changes = self.store.changes();
        loop {
            if changes.changed().await.is_err()
                || self
                    .store
                    .call(|db| db.has_foreground())
                    .await
                    .unwrap_or(true)
            {
                return;
            }
        }
    }

    async fn extract(&self, job: &LearnJob) -> Result<Vec<Candidate>, String> {
        let connected = self.provider(&job.model).await?;
        let key = connected.key.as_ref().map(Secret::expose);
        let _slot = connected
            .slots
            .acquire()
            .await
            .map_err(|_| "model queue closed".to_owned())?;
        let response = connected
            .provider
            .generate(&request(job), &|_| {})
            .await
            .map_err(|error| redact(&error.to_string(), key))?;
        if response.finish_reason == FinishReason::Length {
            return Err("the model ran out of output before finishing".to_owned());
        }
        parse(&redact(&response.content, key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_fenced_replies_and_skips_malformed_entries() -> Result<(), String> {
        let text = "```json\n{\"memories\":[{\"kind\":\"procedure\",\"content\":\"Run make\",\
                    \"topics\":[\"Build Steps\"],\"replaces\":1},{\"content\":5},\
                    {\"kind\":\"fact\",\"content\":\"x\",\"replaces\":0}]}\n```\nI skipped {the greeting}.";
        let found = parse(text)?;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind, MemoryKind::Method);
        assert_eq!(found[0].topics, ["build-steps"]);
        assert_eq!(found[0].replaces, Some(0));
        assert_eq!(found[1].replaces, None);
        assert!(parse("I found nothing.").is_err());
        Ok(())
    }
}
