//! The native model and tool loop. Every step is recorded before the next begins, so the loop
//! always continues from storage and never repeats a recorded step.

use crate::{
    context::{self, Shape},
    live::Hub,
    model::{
        FinishReason, ModelError, ModelProvider, ModelRequest, ModelResponse, Provider, ToolCall,
        ToolSpec, Usage,
    },
    resource::{Admission, Governor, Pressure},
    secret::{Secret, redact},
    storage::{
        Attached, Begin, Committed, EXCESS_CALLS, Entry, Execution, Gate, Limit, Observed, Owner,
        StorageError, Store, ToolRequest,
    },
    tool::{self, Effect, Sandbox, Tool},
};
use protocol::{AgentName, InvocationId, MemoryKind, OperationId, Role, RunId, ToolStatus, Update};
use std::{collections::HashSet, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, task::JoinSet};

const MAX_RETRIES: u32 = 3;
const MAX_TOOL_FAILURES: u32 = 6;
const MAX_REPEATS: u32 = 4;
const MAX_CALLS_PER_TURN: usize = 16;
const MAX_CALLS_ACCEPTED: usize = 64;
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

pub(crate) struct Harness<'a> {
    pub admission: &'a Admission<'a>,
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

impl Harness<'_> {
    pub(crate) async fn drive(&self, execution: &Execution) -> Result<(), RunError> {
        self.recheck_earlier(execution).await?;
        loop {
            let limit = context::history_bytes(&execution.config);
            let history = self
                .read(execution, move |db, e| db.transcript(e, limit))
                .await?;
            if let Some(batch) = pending_calls(&history, execution.run) {
                self.batch(execution, batch).await?;
                // Calls left unanswered wait for another agent or for the user.
                if self.read(execution, |db, e| db.suspend(e)).await? {
                    return Ok(());
                }
                continue;
            }
            let usage = self.read(execution, |db, e| db.usage(e)).await?;
            if let Some(reason) = usage.stall.clone() {
                return self.exhaust(execution, Limit::Stalled, Some(reason)).await;
            }
            if usage.tool_failures >= MAX_TOOL_FAILURES && usage.failing_turns > 1 {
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
                self.check_requirements(execution).await?;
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
                    Committed::Continue => continue,
                    Committed::Accepted | Committed::Ended => return Ok(()),
                }
            }
            self.read(execution, move |db, e| {
                db.record_tool_turn(e, invocation, &response)
            })
            .await?;
        }
    }

    async fn check_requirements(&self, execution: &Execution) -> Result<(), RunError> {
        let wanted = self.read(execution, |db, e| db.wanted_checks(e)).await?;
        if wanted.is_empty() {
            return Ok(());
        }
        let sandbox = self.sandbox.clone();
        let limit = output_limit(execution);
        let results = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                wanted
                    .into_iter()
                    .map(|(id, path, contains)| {
                        let call = ToolCall {
                            id: String::new(),
                            name: Tool::SearchFiles.name().to_owned(),
                            arguments: serde_json::json!({ "query": contains, "path": path }),
                            origin: None,
                            extra: None,
                        };
                        let found = tool::execute(&sandbox, &call, limit).is_ok_and(|output| {
                            output.lines().any(|line| line.contains(&contains))
                        });
                        (id, found)
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
        self.read(execution, move |db, e| db.record_checks(e, &results))
            .await?;
        Ok(())
    }

    async fn exhaust(
        &self,
        execution: &Execution,
        limit: Limit,
        detail: Option<String>,
    ) -> Result<(), RunError> {
        match self
            .read(execution, move |db, e| {
                db.exhaust(e, limit, detail.as_deref())
            })
            .await
        {
            Ok(()) | Err(StorageError::Superseded) => Ok(()),
            Err(error) => Err(error.into()),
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
        let mut directly = false;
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
                let (begun, mut request) = match begun {
                    Begin::Ready(begun, request) => (begun, request),
                    Begin::Repaired => return Ok(Generated::Repaired),
                    Begin::Ended => return Ok(Generated::Ended),
                    Begin::Stopped(reason) => return failed(reason.to_owned()),
                };
                invocation = begun;
                request.answer_directly = directly;
                let draft = |text: &str| {
                    let text = text.to_owned();
                    self.hub.publish(execution.run, Update::Draft { text });
                };
                match self.provider.generate(&request, &draft).await {
                    Ok(response) => {
                        directly |= said_nothing(&response);
                        validate(response, &request)
                    }
                    Err(error) => Err((error, None)),
                }
            };
            let (error, usage) = match result {
                Ok(response) => return Ok(Generated::Response(invocation, response)),
                Err(rejected) => rejected,
            };
            let uncertain = matches!(error, ModelError::Interrupted(_));
            self.read(execution, move |db, e| {
                db.fail_invocation(e, invocation, usage, uncertain)
            })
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
                    self.admission.rest(backoff(retries, retry_after)).await;
                }
                ModelError::Interrupted(_) if retries < MAX_RETRIES => {
                    retries += 1;
                    self.admission.rest(backoff(retries, None)).await;
                }
                ModelError::Transient { .. } | ModelError::Interrupted(_) => {
                    return failed(format!("{reason} (gave up after {MAX_RETRIES} retries)"));
                }
                ModelError::ContextOverflow(_) if tight < MAX_TIGHTENING => tight += 1,
                ModelError::Terminal(_) | ModelError::ContextOverflow(_) => return failed(reason),
            }
        }
    }

    async fn batch(&self, execution: &Execution, batch: Batch) -> Result<(), RunError> {
        let limit = output_limit(execution);
        let mut calls = batch.calls.into_iter().peekable();
        while let Some(first) = calls.next() {
            let mut segment = vec![first];
            if independent(&segment[0]) {
                while let Some(next) = calls.next_if(independent) {
                    segment.push(next);
                }
            }
            if !self
                .segment(execution, batch.invocation, segment, limit)
                .await?
            {
                break;
            }
        }
        Ok(())
    }

    async fn segment(
        &self,
        execution: &Execution,
        invocation: InvocationId,
        segment: Vec<Pending>,
        limit: usize,
    ) -> Result<bool, RunError> {
        let requests = segment
            .iter()
            .map(|pending| {
                let known = Tool::named(&pending.call.name);
                ToolRequest {
                    call: pending.call.clone(),
                    tool: known.map(Tool::name),
                    // An unregistered name is never run, so replaying it can do nothing.
                    effect: known.map_or(Effect::Pure, Tool::effect),
                    refusal: pending.excess.then(excess),
                }
            })
            .collect();
        let gates = self
            .read(execution, move |db, e| {
                db.admit(e, invocation, requests, MAX_REPEATS)
            })
            .await?;
        let mut ready = Vec::new();
        for (pending, gate) in segment.into_iter().zip(gates) {
            match gate {
                Gate::Run(operation) => ready.push((operation, pending.call)),
                Gate::Refused => {
                    self.publish_tool(execution.run, &pending.call.summary(), ToolStatus::Failed);
                }
                Gate::Asked => {}
                Gate::Outdated(reason) => {
                    self.outdated(execution.run, reason);
                    return Ok(false);
                }
                Gate::Revoked => return Err(StorageError::Superseded.into()),
                Gate::Repeated => {
                    let summary = pending.call.summary();
                    return failed(format!("the model kept repeating `{summary}`"));
                }
            }
        }
        match ready.first().map(|(_, call)| Tool::named(&call.name)) {
            Some(Some(Tool::Delegate)) => {
                for (operation, call) in ready {
                    self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
                    self.delegate(execution, operation, &call).await?;
                }
            }
            Some(Some(tool @ (Tool::RecallMemory | Tool::Remember))) => {
                for (operation, call) in ready {
                    self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
                    self.memory(execution, operation, tool, &call).await?;
                }
            }
            Some(Some(tool @ (Tool::Progress | Tool::StopHelper))) => {
                for (operation, call) in ready {
                    let call_id = call.id.clone();
                    let arguments = call.arguments.clone();
                    self.read(execution, move |db, e| match tool {
                        Tool::Progress => db.progress_tool(e, operation, &call_id, &arguments),
                        _ => {
                            let cited = arguments["call"].as_str().unwrap_or_default().to_owned();
                            db.stop_helper_tool(e, operation, &call_id, &cited)
                        }
                    })
                    .await?;
                    self.publish_tool(execution.run, &call.summary(), ToolStatus::Succeeded);
                }
            }
            _ => self.execute(execution, ready, limit).await?,
        }
        Ok(true)
    }

    async fn execute(
        &self,
        execution: &Execution,
        calls: Vec<(OperationId, ToolCall)>,
        limit: usize,
    ) -> Result<(), RunError> {
        let mut waiting = calls.into_iter();
        let mut running = JoinSet::new();
        loop {
            while running.len() < self.governor.tool_width() {
                let Some((operation, call)) = waiting.next() else {
                    break;
                };
                self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
                let governor = Arc::clone(&self.governor);
                let sandbox = self.sandbox.clone();
                running.spawn(async move {
                    let ran = call.clone();
                    let outcome = governor
                        .run_tool(TOOL_TIMEOUT, move || tool::execute(&sandbox, &ran, limit))
                        .await
                        .and_then(|outcome| outcome);
                    (operation, call, outcome)
                });
            }
            let Some(done) = running.join_next().await else {
                return Ok(());
            };
            let (operation, call, outcome) =
                done.map_err(|error| RunError::Failed(format!("tool crashed: {error}")))?;
            let succeeded = outcome.is_ok();
            let output = self.clean(&outcome.unwrap_or_else(|error| format!("error: {error}")));
            let call_id = call.id.clone();
            self.read(execution, move |db, e| {
                db.finish_tool(e, operation, &call_id, succeeded, &output)
            })
            .await?;
            let status = if succeeded {
                ToolStatus::Succeeded
            } else {
                ToolStatus::Failed
            };
            self.publish_tool(execution.run, &call.summary(), status);
        }
    }

    async fn attach(&self, execution: &Execution) -> Result<(), RunError> {
        let unread = self
            .read(execution, |db, e| db.unread_attachments(e))
            .await?;
        if unread.references.is_empty() && unread.unfinished.is_none() {
            return Ok(());
        }
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let permit = self.governor.tool().await;
        let files = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let run = |name: &str, arguments| {
                let call = ToolCall {
                    id: String::new(),
                    name: name.to_owned(),
                    arguments,
                    origin: None,
                    extra: None,
                };
                let content = tool::execute(&sandbox, &call, limit)
                    .unwrap_or_else(|error| format!("error: {error}"));
                redact(&content, keys.iter().map(String::as_str))
            };
            let mut files: Vec<Attached> = unread
                .references
                .into_iter()
                .filter(|r| r.from.is_some() || sandbox.measure(r).is_ok())
                .map(|reference| Attached {
                    content: run(Tool::ReadFile.name(), reference.arguments()),
                    reference: Some(reference),
                    step: None,
                })
                .collect();
            let Some(unfinished) = unread.unfinished else {
                return files;
            };
            files.push(Attached {
                reference: None,
                step: None,
                content: unfinished.header,
            });
            for step in unfinished.steps {
                let arguments = serde_json::from_str(&step.arguments).unwrap_or_default();
                files.push(Attached {
                    content: run(&step.tool, arguments),
                    reference: None,
                    step: Some(step),
                });
            }
            for report in unfinished.reports {
                let holds = report
                    .observed
                    .iter()
                    .all(|observed| !changed(&sandbox, &keys, observed, limit));
                if holds {
                    files.push(Attached {
                        reference: None,
                        step: Some(report.step),
                        content: report.content,
                    });
                }
            }
            files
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

    async fn recheck_earlier(&self, execution: &Execution) -> Result<(), RunError> {
        let bytes = context::history_bytes(&execution.config);
        let earlier = self
            .read(execution, move |db, e| db.earlier_observations(e, bytes))
            .await?;
        if earlier.is_empty() {
            return Ok(());
        }
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let checked: Vec<RunId> = earlier.iter().map(|(run, _)| *run).collect();
        let stale = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                let mut known: std::collections::HashMap<(String, String, String), bool> =
                    std::collections::HashMap::new();
                earlier
                    .into_iter()
                    .filter(|(_, seen)| {
                        seen.iter().any(|observed| {
                            let key = (
                                observed.tool.clone(),
                                observed.arguments.clone(),
                                observed.before.clone(),
                            );
                            *known
                                .entry(key)
                                .or_insert_with(|| changed(&sandbox, &keys, observed, limit))
                        })
                    })
                    .map(|(run, _)| run)
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or(checked);
        if !stale.is_empty() {
            self.read(execution, move |db, e| db.mark_outdated(e, &stale))
                .await?;
        }
        Ok(())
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
        let stale = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                seen.into_iter()
                    .filter(|observed| changed(&sandbox, &keys, observed, limit))
                    .map(|observed| observed.owner)
                    .collect::<Vec<_>>()
            })
            .await;
        Ok(stale.unwrap_or_else(|_| vec![Owner::Request]))
    }

    /// Queues the other agent's task. The call is answered when that run ends.
    async fn delegate(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        let delegated = match tool::delegation(call) {
            Ok(request) if self.reused(execution, operation, call, &request).await? => {
                return Ok(());
            }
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

    async fn reused(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
        request: &tool::Delegation,
    ) -> Result<bool, RunError> {
        let (agent, task) = (request.agent.clone(), request.task.clone());
        let found = self
            .read(execution, move |db, e| db.reusable_report(e, &agent, &task))
            .await?;
        let Some((child, seen)) = found else {
            return Ok(false);
        };
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let holds = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                !seen
                    .iter()
                    .any(|observed| changed(&sandbox, &keys, observed, limit))
            })
            .await
            .unwrap_or(false);
        if !holds {
            return Ok(false);
        }
        let (agent, task, id) = (request.agent.clone(), request.task.clone(), call.id.clone());
        Ok(self
            .read(execution, move |db, e| {
                db.reuse_report(e, operation, &id, child, &agent, &task)
            })
            .await?)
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

fn output_limit(execution: &Execution) -> usize {
    let (context, output) = execution.config.model.token_limits();
    let input_bytes = context.saturating_sub(output) as usize * 3;
    (input_bytes / 3).clamp(1024, MAX_TOOL_OUTPUT)
}

struct Pending {
    call: ToolCall,
    excess: bool,
}

struct Batch {
    invocation: InvocationId,
    calls: Vec<Pending>,
}

fn independent(pending: &Pending) -> bool {
    pending.excess
        || !matches!(
            Tool::named(&pending.call.name),
            Some(
                Tool::Delegate
                    | Tool::RecallMemory
                    | Tool::Remember
                    | Tool::Progress
                    | Tool::StopHelper
            )
        )
}

fn excess() -> String {
    format!("{EXCESS_CALLS}: only {MAX_CALLS_PER_TURN} run per turn, ask again for this one")
}

fn pending_calls(history: &[Entry], run: RunId) -> Option<Batch> {
    let current: Vec<&Entry> = history.iter().filter(|e| e.run == run).collect();
    let turn = current
        .iter()
        .rposition(|e| e.message.role == Role::Assistant)?;
    let answered: HashSet<&str> = current[turn..]
        .iter()
        .filter_map(|e| e.message.tool_call_id.as_deref())
        .collect();
    let asked = &current[turn].message.tool_calls;
    let calls: Vec<Pending> = asked
        .iter()
        .enumerate()
        .filter(|(_, call)| !answered.contains(call.id.as_str()))
        .map(|(position, call)| Pending {
            call: call.clone(),
            excess: position >= MAX_CALLS_PER_TURN,
        })
        .collect();
    let invocation = current[turn].invocation?;
    (!calls.is_empty()).then_some(Batch { invocation, calls })
}

/// Rejects responses that must not be accepted or executed.
fn validate(
    response: ModelResponse,
    request: &ModelRequest,
) -> Result<ModelResponse, (ModelError, Option<Usage>)> {
    match problem(&response, request) {
        None => Ok(response),
        Some(error) => Err((error, Some(response.usage))),
    }
}

fn said_nothing(response: &ModelResponse) -> bool {
    response.tool_calls.is_empty() && response.content.trim().is_empty()
}

fn problem(response: &ModelResponse, request: &ModelRequest) -> Option<ModelError> {
    if response.finish_reason == FinishReason::Length {
        return Some(ModelError::Terminal(format!(
            "the model hit its output limit of {} tokens before finishing; \
             raise max_output_tokens or the server's context length",
            request.max_output_tokens
        )));
    }
    if response.content.len() > MAX_ANSWER_BYTES {
        return Some(ModelError::Terminal("the answer is too large".to_owned()));
    }
    if said_nothing(response) {
        return Some(ModelError::transient(
            "the model returned an empty response",
        ));
    }
    if response.tool_calls.is_empty() {
        return None;
    }
    if request.tools.is_empty() {
        return Some(ModelError::Terminal(
            "the model requested tools although none were offered".to_owned(),
        ));
    }
    let ids: HashSet<&str> = response.tool_calls.iter().map(|c| c.id.as_str()).collect();
    if ids.len() != response.tool_calls.len() || ids.len() > MAX_CALLS_ACCEPTED {
        return Some(ModelError::transient("the model sent malformed tool calls"));
    }
    None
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
