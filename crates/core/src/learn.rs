//! Learns from finished conversations when nothing else wants the machine.

use crate::storage::learned_relations::{
    Suggestion, Usage, deterministic, may_offer, valid_suggestion,
};
use crate::{
    agent::Inner,
    model::{FinishReason, Message, ModelError, ModelProvider, ModelRequest, Role},
    resource::Pressure,
    secret::{Secret, redact},
    storage::{Candidate, LearnJob, Published, StorageError},
};
use protocol::MemoryKind;
use serde::Deserialize;
use std::{fmt::Write, sync::Arc, time::Duration};
use tokio::time;

const QUIET: Duration = Duration::from_secs(2);
const LONGEST_WAIT: Duration = Duration::from_secs(10);
const PRESSURE_RETRY: Duration = Duration::from_secs(30);
const DEADLINE: Duration = Duration::from_secs(5 * 60);
const MAX_CANDIDATES: usize = 5;
const MAX_LEARNING_OUTPUT: u32 = 1024;
const MAX_RELATION_BYTES: usize = 256;
const RELATIONS: &str = "Optionally add `relations` with at most two objects containing subject, predicate, object, and quote. \
    Use uses, depends_on, verifies_with, part_of, or connects_to. Copy one exact affirmative user or tool sentence as quote. \
    For 'Vault is required by Gateway' use Gateway, depends_on, Vault. Skip negation, plans, guesses, ambiguous references, \
    pronouns and past changes. Leave relations empty when unsure. Keep the field under 256 UTF-8 bytes.";

const DREAM: &str = "You look back over an assistant's finished tasks with one user. Suggest \
    only lasting facts or procedures that would help later and are not already known, or a known \
    note that a newer task shows is outdated. A later task outranks an earlier one. Never guess, \
    never repeat a task, keep nothing secret. Most batches hold nothing worth keeping.\n\
    Reply with JSON only: {\"memories\":[{\"kind\":\"fact\" or \"procedure\",\
    \"content\":\"one self-contained sentence\",\"quote\":\"words copied exactly from the \
    tasks\",\"topics\":[\"short-tag\"],\"replaces\":number of a known note this one makes \
    outdated, or null}]}\n\
    Reply {\"memories\":[]} when there is nothing.";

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
    #[serde(default)]
    relations: serde_json::Value,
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
fn parse(text: &str) -> Result<(Vec<Candidate>, Vec<Suggestion>), String> {
    let start = text.find('{').ok_or("the model did not reply with JSON")?;
    let reply = serde_json::Deserializer::from_str(&text[start..])
        .into_iter::<Reply>()
        .next()
        .ok_or("the model did not reply with JSON")?
        .map_err(|error| format!("unreadable reply: {error}"))?;
    let relations = if reply.relations.to_string().len() <= MAX_RELATION_BYTES {
        reply
            .relations
            .as_array()
            .into_iter()
            .flatten()
            .take(2)
            .filter_map(|value| serde_json::from_value::<Suggestion>(value.clone()).ok())
            .filter(valid_suggestion)
            .collect()
    } else {
        Vec::new()
    };
    let memories = reply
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
        .collect();
    Ok((memories, relations))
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
    let heading = if job.dream.is_some() {
        "Finished tasks, oldest first"
    } else {
        "Conversation to learn from"
    };
    let _ = write!(text, "\n{heading}:\n{}", job.transcript);
    let instructions = if job.dream.is_some() {
        DREAM.to_owned()
    } else if may_offer(job.relation_sources()) {
        format!("{INSTRUCTIONS}\n{RELATIONS}")
    } else {
        INSTRUCTIONS.to_owned()
    };
    ModelRequest {
        messages: vec![
            Message::new(Role::System, instructions),
            Message::new(Role::User, text),
        ],
        tools: Vec::new(),
        max_output_tokens: job.model.token_limits().1.min(MAX_LEARNING_OUTPUT),
        terse_json: true,
        answer_directly: false,
    }
}

enum Outcome {
    /// Look again once something changes.
    Idle,
    /// A job waits for memory to free up.
    Pressed,
    Worked,
}

struct Extraction {
    candidates: Vec<Candidate>,
    relations: Vec<Suggestion>,
    usage: Option<Usage>,
    error: Option<String>,
}

impl Inner {
    /// Sleeps until something is committed, then works through waiting jobs.
    pub(crate) async fn learner(self: Arc<Self>) {
        let mut changes = self.store.changes();
        loop {
            // Let a burst of work pass before looking.
            let latest = time::Instant::now() + LONGEST_WAIT;
            loop {
                tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    changed = changes.changed() => if changed.is_err() { return },
                    () = time::sleep(QUIET) => break,
                    () = time::sleep_until(latest) => break,
                }
            }
            let outcome = loop {
                let outcome = tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    outcome = self.learn_once() => outcome,
                };
                if !matches!(outcome, Ok(Outcome::Worked)) {
                    break outcome;
                }
                tokio::task::yield_now().await;
            };
            let wait = match outcome {
                Ok(Outcome::Idle | Outcome::Worked) => None,
                Ok(Outcome::Pressed) => Some(PRESSURE_RETRY),
                Err(error) => {
                    tracing::warn!(%error, "could not learn from a conversation");
                    Some(PRESSURE_RETRY)
                }
            };
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                changed = changes.changed() => if changed.is_err() { return },
                () = self.learning_asked.notified() => {}
                () = time::sleep(wait.unwrap_or_default()), if wait.is_some() => {}
            }
        }
    }

    async fn learn_once(&self) -> Result<Outcome, StorageError> {
        if self.store.call(|db| db.has_foreground()).await? {
            return Ok(Outcome::Idle);
        }
        let pressure = self.governor.pressure();
        if pressure == Pressure::Critical {
            return Ok(Outcome::Pressed);
        }
        if self
            .store
            .call(|db| {
                if db.has_foreground()? || !db.connections_pending()? {
                    return Ok(false);
                }
                db.project_connections()
            })
            .await?
        {
            return Ok(Outcome::Worked);
        }
        if pressure != Pressure::Normal {
            return Ok(Outcome::Pressed);
        }
        let Some(job) = self
            .store
            .call(|db| {
                if db.has_foreground()? {
                    return Ok(None);
                }
                match db.next_learn_job()? {
                    Some(job) => Ok(Some(job)),
                    None => db.next_dream_job(),
                }
            })
            .await?
        else {
            return Ok(Outcome::Idle);
        };
        if self.governor.pressure() != Pressure::Normal {
            self.store.call(move |db| db.refund_learning(&job)).await?;
            return Ok(Outcome::Pressed);
        }
        // Nothing may be left to read, for example after forgetting: no model call then.
        let relations = deterministic(job.relation_sources());
        let result = if job.transcript.is_empty() || job.deterministic_only {
            Ok(Extraction {
                candidates: Vec::new(),
                relations: Vec::new(),
                usage: None,
                error: None,
            })
        } else {
            tokio::select! {
                result = time::timeout(DEADLINE, self.extract(&job)) => {
                    result.unwrap_or_else(|_| Err("learning took too long".to_owned()))
                }
                // The job stays as it was and runs again later.
                () = self.foreground_arrives() => return Ok(Outcome::Idle),
            }
        };
        if let Ok(Extraction {
            usage: Some(usage), ..
        }) = &result
        {
            let spent = usage.reported();
            let job = job.clone();
            self.store
                .call(move |db| db.settle_learning(&job, spent))
                .await?;
        }
        self.store
            .call(move |db| match result {
                Ok(Extraction {
                    candidates,
                    relations: offered,
                    usage,
                    error,
                }) => {
                    if candidates.is_empty()
                        && relations.is_empty()
                        && offered.is_empty()
                        && let Some(reason) = &error
                    {
                        return db.learn_failed_with_usage(&job, reason, usage.as_ref());
                    }
                    let mut ordered = offered;
                    ordered.extend(relations);
                    match db.publish_extraction(
                        &job,
                        &candidates,
                        &ordered,
                        usage.as_ref(),
                        error.as_deref(),
                    )? {
                        Published::Done(_) => Ok(()),
                        Published::Stale => db.learn_failed(&job, "the notes changed meanwhile"),
                    }
                }
                Err(reason) => {
                    if relations.is_empty() {
                        db.learn_failed(&job, &reason)
                    } else {
                        db.publish_extraction(&job, &[], &relations, None, Some(&reason))?;
                        Ok(())
                    }
                }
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

    async fn extract(&self, job: &LearnJob) -> Result<Extraction, String> {
        let connected = self.provider(&job.model).await?;
        let key = connected.key.as_ref().map(Secret::expose);
        let gate = &connected.gate;
        let mut since = None;
        let _pass = loop {
            let turn = gate.ready(DEADLINE, &mut since).await?;
            if let Some(pass) = gate.pass(turn, true).await? {
                break pass;
            }
        };
        let request = request(job);
        let equivalent_input = request
            .messages
            .iter()
            .map(|message| message.content.len().div_ceil(3) + 4)
            .sum();
        let response = connected
            .provider
            .generate(&request, &|_| gate.open())
            .await
            .map_err(|error| {
                let reason = redact(&error.to_string(), key);
                if let ModelError::Transient { retry_after, .. } = error {
                    gate.refuse(&reason, retry_after);
                }
                reason
            })?;
        gate.open();
        let usage = Some(Usage::new(equivalent_input, response.usage));
        let result = if response.finish_reason == FinishReason::Length {
            Err("the model ran out of output before finishing".to_owned())
        } else {
            parse(&redact(&response.content, key))
        };
        Ok(match result {
            Ok((candidates, relations)) => Extraction {
                candidates,
                relations,
                usage,
                error: None,
            },
            Err(reason) => Extraction {
                candidates: Vec::new(),
                relations: Vec::new(),
                usage,
                error: Some(reason),
            },
        })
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
        let (found, _) = parse(text)?;
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].kind, MemoryKind::Method);
        assert_eq!(found[0].topics, ["build-steps"]);
        assert_eq!(found[0].replaces, Some(0));
        assert_eq!(found[1].replaces, None);
        assert!(parse("I found nothing.").is_err());
        Ok(())
    }

    #[test]
    fn malformed_relationships_leave_ordinary_learning_intact() -> Result<(), String> {
        let malformed = r#"{"memories":[{"kind":"fact","content":"The staging host is marlin"}],"relations":{"quote":6}}"#;
        let (memories, relations) = parse(malformed)?;
        assert_eq!(memories.len(), 1);
        assert!(relations.is_empty());
        let inverted = r#"{"memories":[],"relations":[{"subject":"Gateway","predicate":"depends_on","object":"Vault","quote":"Vault is required by Gateway."}]}"#;
        assert_eq!(parse(inverted)?.1.len(), 1);
        let unsupported = inverted.replace(" is required", " is not required");
        assert!(parse(&unsupported)?.1.is_empty());
        Ok(())
    }
}
