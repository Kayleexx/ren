//! The native model and tool loop. Every step is recorded before the next begins, so the loop
//! always continues from storage and never repeats a recorded step.

use crate::{
    context::{self, Shape},
    live::Hub,
    model::{
        FinishReason, ModelError, ModelProvider, ModelRequest, ModelResponse, Provider, ToolCall,
        ToolSpec,
    },
    resource::{Governor, Pressure},
    secret::{Secret, redact},
    storage::{
        Attached, Authorization, Begin, Committed, Entry, Execution, Observed, Owner, StorageError,
        Store,
    },
    tool::{self, Effect, Sandbox, Tool},
};
use protocol::{
    AgentName, InvocationId, MemoryKind, OperationId, Role, RunId, ToolStatus, Update,
    state::OperationState,
};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time};

const MAX_STEPS: u32 = 20;
const MAX_RUN_TOKENS: u64 = 400_000;
const MAX_RETRIES: u32 = 3;
const MAX_TOOL_FAILURES: u32 = 6;
const MAX_REPEATS: u32 = 4;
const MAX_CALLS_PER_TURN: usize = 8;
const MAX_ANSWER_BYTES: usize = 256 * 1024;
const MAX_TOOL_OUTPUT: usize = 32 * 1024;
const TOOL_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_TIGHTENING: u32 = 2;
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    /// A reason the user can act on.
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

pub(crate) struct Harness {
    pub store: Store,
    pub hub: Arc<Hub>,
    pub provider: Provider,
    pub key: Option<Secret>,
    pub sandbox: Sandbox,
    /// Shared by every agent using the same model server.
    pub model_slots: Arc<Semaphore>,
    pub use_tools: bool,
    pub governor: Arc<Governor>,
    pub local_model: bool,
}

impl Harness {
    pub(crate) async fn drive(&self, execution: &Execution) -> Result<(), RunError> {
        loop {
            let limit = context::history_bytes(&execution.config);
            let history = self
                .read(execution, move |db, e| db.transcript(e, limit))
                .await?;
            let pending = pending_calls(&history, execution.run);
            if let Some((invocation, calls)) = pending {
                for call in calls {
                    if !self.tool(execution, invocation, call).await? {
                        break;
                    }
                }
                // Calls left unanswered wait for another agent or for the user.
                if self.read(execution, |db, e| db.suspend(e)).await? {
                    return Ok(());
                }
                continue;
            }
            let usage = self.read(execution, |db, e| db.usage(e)).await?;
            if usage.steps >= MAX_STEPS {
                return failed(format!("stopped after {MAX_STEPS} model turns"));
            }
            if usage.tokens >= MAX_RUN_TOKENS {
                return failed("stopped: the task used its token budget".to_owned());
            }
            if usage.tool_failures >= MAX_TOOL_FAILURES {
                return failed("stopped after repeated invalid or failing tool calls".to_owned());
            }
            // Read every turn, so a changed permission applies from the next call.
            let tools = if self.use_tools {
                let (tools, delegates) = self.read(execution, |db, e| db.offered(e)).await?;
                tools
                    .into_iter()
                    .map(|tool| spec(tool, &delegates))
                    .collect()
            } else {
                Vec::new()
            };
            let (invocation, mut response) = match self.generate(execution, tools).await? {
                Generated::Response(invocation, response) => (invocation, response),
                Generated::Repaired => continue,
                Generated::Ended => return Ok(()),
            };
            let origin = execution.config.model.identity();
            for call in &mut response.tool_calls {
                call.origin = Some(origin.clone());
            }
            if response.tool_calls.is_empty() {
                let stale = self.stale_observations(execution).await?;
                if !stale.is_empty() {
                    self.read(execution, move |db, e| {
                        db.start_over(e, invocation, &response, &stale)
                    })
                    .await?;
                    self.outdated(execution.run, "a file it read has changed");
                    continue;
                }
                let committed = self
                    .read(execution, move |db, e| {
                        db.complete(e, invocation, &response)
                    })
                    .await?;
                match committed {
                    Committed::Outdated(reason) => {
                        self.outdated(execution.run, reason);
                        continue;
                    }
                    Committed::Accepted | Committed::Ended => return Ok(()),
                }
            }
            self.read(execution, move |db, e| {
                db.record_tool_turn(e, invocation, &response)
            })
            .await?;
        }
    }

    /// Runs one storage operation for this execution.
    async fn read<T: Send + 'static>(
        &self,
        execution: &Execution,
        operation: impl FnOnce(&mut crate::storage::Database, &Execution) -> Result<T, StorageError>
        + Send
        + 'static,
    ) -> Result<T, StorageError> {
        let execution = execution.clone();
        self.store
            .call(move |database| operation(database, &execution))
            .await
    }

    /// Calls the model, retrying transient failures a bounded number of times.
    async fn generate(
        &self,
        execution: &Execution,
        tools: Vec<ToolSpec>,
    ) -> Result<Generated, RunError> {
        self.attach(execution).await?;
        let mut retries = 0;
        let mut tight = u32::from(self.local_model && self.governor.pressure() > Pressure::Normal);
        loop {
            let tools = tools.clone();
            let invocation;
            let result = {
                if self.model_slots.available_permits() == 0 {
                    self.waiting(execution.run, Some("waiting for the model to be free"));
                }
                let _slot = self
                    .model_slots
                    .acquire()
                    .await
                    .map_err(|_| RunError::Failed("model queue closed".to_owned()))?;
                let _tight = match self.local_model {
                    true => self.governor.local_inference().await,
                    false => None,
                };
                self.waiting(execution.run, None);
                let shape = Shape {
                    tight,
                    appends: self.provider.appends(),
                };
                let limit = context::history_bytes(&execution.config);
                let begun = self
                    .read(execution, move |db, e| {
                        db.begin_invocation(e, limit, |snapshot| {
                            let (request, record, blocks) =
                                context::build(&e.config, e.run, snapshot, tools, shape)?;
                            let record = serde_json::to_string(&record)
                                .map_err(|error| error.to_string())?;
                            Ok((request, record, blocks))
                        })
                    })
                    .await?;
                let (begun, request) = match begun {
                    Begin::Ready(begun, request) => (begun, request),
                    Begin::Repaired => return Ok(Generated::Repaired),
                    Begin::Ended => return Ok(Generated::Ended),
                };
                invocation = begun;
                let draft = |text: &str| {
                    let text = text.to_owned();
                    self.hub.publish(execution.run, Update::Draft { text });
                };
                self.provider
                    .generate(&request, &draft)
                    .await
                    .and_then(|response| validate(response, &request))
            };
            let error = match result {
                Ok(response) => return Ok(Generated::Response(invocation, response)),
                Err(error) => error,
            };
            self.read(execution, move |db, e| db.fail_invocation(e, invocation))
                .await?;
            let reason = self.clean(&error.to_string());
            self.hub.publish(
                execution.run,
                Update::DraftDiscarded {
                    reason: reason.clone(),
                },
            );
            match error {
                ModelError::Transient { retry_after, .. } if retries < MAX_RETRIES => {
                    retries += 1;
                    time::sleep(backoff(retries, retry_after)).await;
                }
                ModelError::Transient { .. } => {
                    return failed(format!("{reason} (gave up after {MAX_RETRIES} retries)"));
                }
                ModelError::ContextOverflow(_) if tight < MAX_TIGHTENING => tight += 1,
                ModelError::Terminal(_) | ModelError::ContextOverflow(_) => return failed(reason),
            }
        }
    }

    async fn tool(
        &self,
        execution: &Execution,
        invocation: InvocationId,
        call: ToolCall,
    ) -> Result<bool, RunError> {
        let known = Tool::named(&call.name);
        // An unregistered name is never run, so replaying it can do nothing.
        let effect = known.map_or(Effect::Pure, Tool::effect);
        let recorded = call.clone();
        let record = self
            .read(execution, move |db, e| {
                db.begin_tool(e, invocation, &recorded, effect)
            })
            .await?;
        if record.status != OperationState::Intent {
            return Err(StorageError::Superseded.into());
        }
        let repeated = call.clone();
        let repeats = self
            .read(execution, move |db, e| db.repeats(e, &repeated))
            .await?;
        if repeats > MAX_REPEATS {
            return failed(format!("the model kept repeating `{}`", call.summary()));
        }
        let summary = call.summary();
        if let Some(tool) = known {
            let operation = record.id;
            let authorization = self
                .read(execution, move |db, e| {
                    db.authorize(e, operation, tool.name())
                })
                .await?;
            match authorization {
                Authorization::Allowed => {}
                Authorization::Asked => return Ok(true),
                Authorization::Outdated(reason) => {
                    self.outdated(execution.run, reason);
                    return Ok(false);
                }
                Authorization::Revoked => return Err(StorageError::Superseded.into()),
                Authorization::Denied => {
                    let refusal = format!("this agent is not allowed to use {}", tool.name());
                    self.refuse(execution, record.id, &call, Err(refusal))
                        .await?;
                    return Ok(true);
                }
            }
        }
        self.publish_tool(execution.run, &summary, ToolStatus::Started);
        match known {
            Some(Tool::Delegate) => {
                self.delegate(execution, record.id, &call).await?;
                return Ok(true);
            }
            Some(tool @ (Tool::RecallMemory | Tool::Remember)) => {
                self.memory(execution, record.id, tool, &call).await?;
                return Ok(true);
            }
            _ => {}
        }

        // Replaying an unfinished intent is safe: every tool run here is pure or read-only,
        // and `execute` never runs anything it does not register.
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let call_id = call.id.clone();
        let _permit = self.governor.tool().await;
        let work = tokio::task::spawn_blocking(move || tool::execute(&sandbox, &call, limit));
        let outcome = match time::timeout(TOOL_TIMEOUT, work).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(error)) => Err(format!("tool crashed: {error}")),
            Err(_) => Err("tool timed out".to_owned()),
        };
        let succeeded = outcome.is_ok();
        let output = self.clean(&outcome.unwrap_or_else(|error| format!("error: {error}")));
        self.read(execution, move |db, e| {
            db.finish_tool(e, record.id, &call_id, succeeded, &output)
        })
        .await?;
        let status = if succeeded {
            ToolStatus::Succeeded
        } else {
            ToolStatus::Failed
        };
        self.publish_tool(execution.run, &summary, status);
        Ok(true)
    }

    async fn attach(&self, execution: &Execution) -> Result<(), RunError> {
        let references = self
            .read(execution, |db, e| db.unread_attachments(e))
            .await?;
        if references.is_empty() {
            return Ok(());
        }
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let _permit = self.governor.tool().await;
        let files = tokio::task::spawn_blocking(move || {
            references
                .into_iter()
                .filter(|r| r.from.is_some() || sandbox.measure(r).is_ok())
                .map(|reference| {
                    let call = ToolCall {
                        id: String::new(),
                        name: Tool::ReadFile.name().to_owned(),
                        arguments: reference.arguments(),
                        origin: None,
                        extra: None,
                    };
                    let content = tool::execute(&sandbox, &call, limit)
                        .unwrap_or_else(|error| format!("error: {error}"));
                    Attached {
                        content: redact(&content, keys.iter().map(String::as_str)),
                        reference,
                    }
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|error| RunError::Failed(error.to_string()))?;
        self.read(execution, move |db, e| db.store_attachments(e, &files))
            .await?;
        Ok(())
    }

    fn outdated(&self, run: RunId, reason: &str) {
        let reason = format!("{reason}; refreshing what it affects");
        self.hub.publish(run, Update::DraftDiscarded { reason });
    }

    async fn stale_observations(&self, execution: &Execution) -> Result<Vec<Owner>, RunError> {
        let run = execution.run;
        let seen = self
            .read(execution, move |db, _| db.observations(run))
            .await?;
        if seen.is_empty() {
            return Ok(Vec::new());
        }
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let _permit = self.governor.tool().await;
        let work = tokio::task::spawn_blocking(move || {
            seen.into_iter()
                .filter(|observed| changed(&sandbox, &keys, observed, limit))
                .map(|observed| observed.owner)
                .collect::<Vec<_>>()
        });
        match time::timeout(TOOL_TIMEOUT, work).await {
            Ok(Ok(stale)) => Ok(stale),
            _ => Ok(vec![Owner::Request]),
        }
    }

    /// Queues the other agent's task. The call is answered when that run ends.
    async fn delegate(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        let delegated = match tool::delegation(call) {
            Ok(request) => {
                self.read(execution, move |db, e| {
                    db.delegate(e, operation, &request.agent, &request.task)
                })
                .await?
            }
            Err(error) => Err(error),
        };
        match delegated {
            Ok(()) => Ok(()),
            refused => self.refuse(execution, operation, call, refused).await,
        }
    }

    /// Reads or writes notes; the effect and the answer commit together.
    async fn memory(
        &self,
        execution: &Execution,
        operation: OperationId,
        tool: Tool,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        let call_id = call.id.clone();
        let done = if tool == Tool::RecallMemory {
            match tool::recollection(call) {
                Ok(wanted) => {
                    self.read(execution, move |db, e| {
                        let topic = wanted.topic.as_deref();
                        db.recall_tool(e, operation, &call_id, &wanted.query, topic)
                    })
                    .await?;
                    Ok(())
                }
                Err(error) => Err(error),
            }
        } else {
            match tool::remembering(call) {
                Ok(note) => {
                    let content = self.clean(&note.content);
                    let kind = match note.kind.as_deref() {
                        Some("method" | "procedure") => MemoryKind::Method,
                        _ => MemoryKind::Fact,
                    };
                    self.read(execution, move |db, e| {
                        db.remember_tool(e, operation, &call_id, kind, &content, &note.topics)
                    })
                    .await?;
                    Ok(())
                }
                Err(error) => Err(error),
            }
        };
        if done.is_err() {
            return self.refuse(execution, operation, call, done).await;
        }
        self.publish_tool(execution.run, &call.summary(), ToolStatus::Succeeded);
        Ok(())
    }

    /// Answers a call that will not run.
    async fn refuse(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
        reason: Result<(), String>,
    ) -> Result<(), RunError> {
        let output = format!("error: {}", reason.err().unwrap_or_default());
        let call_id = call.id.clone();
        self.read(execution, move |db, e| {
            db.finish_tool(e, operation, &call_id, false, &output)
        })
        .await?;
        self.publish_tool(execution.run, &call.summary(), ToolStatus::Failed);
        Ok(())
    }

    fn waiting(&self, run: RunId, reason: Option<&str>) {
        let reason = reason.map(str::to_owned);
        self.hub.publish(run, Update::Waiting { reason });
    }

    fn publish_tool(&self, run: RunId, call: &str, status: ToolStatus) {
        let call = call.to_owned();
        self.hub.publish(run, Update::Tool { call, status });
    }

    /// Keeps the provider key out of history, prompts and clients.
    fn clean(&self, text: &str) -> String {
        redact(text, self.key.iter().map(Secret::expose))
    }
}

enum Generated {
    Response(InvocationId, ModelResponse),
    Repaired,
    Ended,
}

fn changed(sandbox: &Sandbox, keys: &[String], observed: &Observed, limit: usize) -> bool {
    let call = ToolCall {
        id: String::new(),
        name: observed.tool.clone(),
        arguments: serde_json::from_str(&observed.arguments).unwrap_or_default(),
        origin: None,
        extra: None,
    };
    let now = tool::execute(sandbox, &call, limit);
    let now = now.unwrap_or_else(|error| format!("error: {error}"));
    redact(&now, keys.iter().map(String::as_str)) != observed.before
}

/// Delegation lists exactly the agents that can be asked.
fn spec(tool: Tool, delegates: &[AgentName]) -> ToolSpec {
    let mut spec = tool.spec();
    if tool == Tool::Delegate {
        let names: Vec<&str> = delegates.iter().map(AgentName::as_str).collect();
        spec.parameters["properties"]["agent"]["enum"] = names.into();
    }
    spec
}

fn failed<T>(reason: String) -> Result<T, RunError> {
    Err(RunError::Failed(reason))
}

/// Room for a few tool results within the input budget.
fn output_limit(execution: &Execution) -> usize {
    let (context, output) = execution.config.model.token_limits();
    let input_bytes = context.saturating_sub(output) as usize * 3;
    (input_bytes / 3).clamp(1024, MAX_TOOL_OUTPUT)
}

/// Tool calls of the latest assistant turn that have no recorded result yet.
fn pending_calls(history: &[Entry], run: RunId) -> Option<(InvocationId, Vec<ToolCall>)> {
    let current: Vec<&Entry> = history.iter().filter(|e| e.run == run).collect();
    let turn = current
        .iter()
        .rposition(|e| e.message.role == Role::Assistant)?;
    let answered: HashSet<&str> = current[turn..]
        .iter()
        .filter_map(|e| e.message.tool_call_id.as_deref())
        .collect();
    let calls: Vec<ToolCall> = current[turn]
        .message
        .tool_calls
        .iter()
        .filter(|call| !answered.contains(call.id.as_str()))
        .cloned()
        .collect();
    let invocation = current[turn].invocation?;
    (!calls.is_empty()).then_some((invocation, calls))
}

/// Rejects responses that must not be accepted or executed.
fn validate(response: ModelResponse, request: &ModelRequest) -> Result<ModelResponse, ModelError> {
    if response.finish_reason == FinishReason::Length {
        return Err(ModelError::Terminal(format!(
            "the model hit its output limit of {} tokens before finishing; \
             raise max_output_tokens or the server's context length",
            request.max_output_tokens
        )));
    }
    if response.content.len() > MAX_ANSWER_BYTES {
        return Err(ModelError::Terminal("the answer is too large".to_owned()));
    }
    if response.tool_calls.is_empty() {
        if response.content.trim().is_empty() {
            return Err(ModelError::transient(
                "the model returned an empty response",
            ));
        }
        return Ok(response);
    }
    if request.tools.is_empty() {
        return Err(ModelError::Terminal(
            "the model requested tools although none were offered".to_owned(),
        ));
    }
    let ids: HashSet<&str> = response.tool_calls.iter().map(|c| c.id.as_str()).collect();
    if ids.len() != response.tool_calls.len() || ids.len() > MAX_CALLS_PER_TURN {
        return Err(ModelError::transient("the model sent malformed tool calls"));
    }
    Ok(response)
}

fn backoff(retry: u32, retry_after: Option<Duration>) -> Duration {
    let base = Duration::from_millis(250) * 2_u32.saturating_pow(retry);
    // Clock noise is enough jitter to keep agents from retrying in step.
    let jitter = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| u64::from(elapsed.subsec_micros() % 250));
    retry_after
        .unwrap_or(base + Duration::from_millis(jitter))
        .min(MAX_BACKOFF)
}
