//! The native model and tool loop. Every step is recorded before the next begins, so the loop
//! always continues from storage and never repeats a recorded step.

use crate::{
    agent::lock,
    context::{self, Shape},
    gate::{Pass, ServerGate, pause},
    guard::{self, NOT_SENT, Outgoing},
    live::Hub,
    model::{
        FinishReason, Message, ModelError, ModelProvider, ModelRequest, ModelResponse, Provider,
        ToolCall, ToolSpec, Usage,
    },
    resource::{Admission, Governor, Pressure},
    secret::{Secret, redact},
    storage::{
        Attached, Begin, Browsed, Committed, EXCESS_CALLS, Entry, Execution, Gate, Limit, Observed,
        Owner, StorageError, Store, ToolRequest, moved,
    },
    tool::{self, Effect, Sandbox, Tool},
    web::{PAGE_SHOWN, Search, Web, clip},
};
use protocol::{
    AgentId, AgentName, InvocationId, MemoryKind, OperationId, Role, RunId, SessionId, ToolStatus,
    Update,
};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{sync::Notify, task::JoinSet, time::Instant};

const MAX_REPEATS: u32 = 4;
const MAX_CALLS_PER_TURN: usize = 16;
const MAX_CALLS_ACCEPTED: usize = 64;
const MAX_ANSWER_BYTES: usize = 256 * 1024;
const MAX_TOOL_OUTPUT: usize = 32 * 1024;
const GATHER: Duration = Duration::from_millis(20);
const TOOL_TIMEOUT: Duration = Duration::from_secs(15);
const LONG_ID: usize = 12;
const MAX_NAMED: usize = 40;

#[derive(Debug, thiserror::Error)]
pub(crate) enum RunError {
    /// A reason the user can act on.
    #[error("{0}")]
    Failed(String),
    #[error(transparent)]
    Storage(#[from] StorageError),
}

#[derive(Debug, Default)]
pub(crate) struct Bypass(Mutex<HashMap<SessionId, (AgentId, usize)>>);

impl Bypass {
    pub(crate) fn is_on(&self, session: SessionId) -> bool {
        lock(&self.0).contains_key(&session)
    }

    pub(crate) fn agents(&self) -> Vec<AgentId> {
        lock(&self.0).values().map(|(agent, _)| *agent).collect()
    }

    pub(crate) fn hold(self: &Arc<Self>, session: SessionId, agent: AgentId) -> Held {
        lock(&self.0).entry(session).or_insert((agent, 0)).1 += 1;
        Held {
            bypass: Arc::clone(self),
            session,
        }
    }
}

#[derive(Debug)]
pub(crate) struct Held {
    bypass: Arc<Bypass>,
    session: SessionId,
}

impl Drop for Held {
    fn drop(&mut self) {
        let mut held = lock(&self.bypass.0);
        if let Some((_, count)) = held.get_mut(&self.session) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.session);
            }
        }
    }
}

pub(crate) struct Harness<'a> {
    pub admission: &'a Admission<'a>,
    pub store: Store,
    pub hub: Arc<Hub>,
    pub provider: Provider,
    pub key: Option<Secret>,
    pub sandbox: Sandbox,
    /// Shared by every agent using the same model server.
    pub gate: Arc<ServerGate>,
    pub use_tools: bool,
    pub governor: Arc<Governor>,
    pub local_model: bool,
    pub silence: Duration,
    pub stuck_after: Duration,
    pub woken: &'a Notify,
    pub web: Arc<Web>,
    pub bypass: Arc<Bypass>,
}

mod check;
mod command;
mod decisions;
mod edges;
mod edits;
mod model_call;
mod objectives;
mod proof;
mod stuck;

use model_call::Generated;

impl Harness<'_> {
    pub(crate) async fn drive(&self, execution: &Execution) -> Result<(), RunError> {
        self.recheck_earlier(execution).await?;
        self.recheck_notes(execution).await?;
        let mut clock = stuck::Clock::new();
        let mut edges = edges::Edges::default();
        loop {
            self.refresh(execution).await?;
            let latest = self.read(execution, |db, e| db.latest_turn(e)).await?;
            if let Some(batch) = pending_calls(&latest, execution.run) {
                self.batch(execution, batch).await?;
                // Calls left unanswered wait for another agent or for the user.
                if self.read(execution, |db, e| db.suspend(e)).await? {
                    return Ok(());
                }
                continue;
            }
            if self.read(execution, |db, e| db.step_aside(e)).await? {
                return Ok(());
            }
            let mut stalled = self.read(execution, |db, e| db.stall(e)).await?;
            if stalled.is_none() {
                stalled = self.overdue(execution, &mut clock).await?;
            }
            if let Some(reason) = stalled {
                clock.restart();
                let gave_up = self
                    .read(execution, move |db, e| db.unstick(e, &reason))
                    .await?;
                match gave_up {
                    Some(why) => return self.exhaust(execution, Limit::Stalled, Some(why)).await,
                    None => continue,
                }
            }
            // Read every turn, so a changed permission applies from the next call.
            let closing = self.read(execution, |db, e| db.closing(e)).await?;
            let tools = if self.use_tools && !closing {
                let (tools, delegates) = self.read(execution, |db, e| db.offered(e)).await?;
                let coordinates = tools.contains(&Tool::Progress);
                let boxes = crate::check::boxes().await;
                let roomy = context::roomy(&execution.config);
                tools
                    .into_iter()
                    .filter(|tool| boxes || *tool != Tool::RunCommand)
                    .filter(|tool| {
                        roomy || !matches!(tool, Tool::NoteDecision | Tool::RecallMemory)
                    })
                    .map(|tool| spec(tool, &delegates, coordinates))
                    .collect()
            } else {
                Vec::new()
            };
            let generated = self.generate(execution, tools, &mut clock).await?;
            let (invocation, mut response) = match generated {
                Generated::Response(invocation, response) => (invocation, response),
                Generated::Repaired => continue,
                Generated::Ended => return Ok(()),
            };
            let origin = execution.config.model.identity();
            for call in &mut response.tool_calls {
                call.origin = Some(origin.clone());
                shorten_id(&mut call.id);
            }
            if !response.tool_calls.is_empty() {
                let ids = response.tool_calls.iter().map(|c| c.id.clone()).collect();
                let ids = self
                    .read(execution, move |db, e| db.distinct_ids(e, ids))
                    .await?;
                for (call, id) in response.tool_calls.iter_mut().zip(ids) {
                    call.id = id;
                }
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
                if self
                    .test(execution, invocation, &response, &mut edges)
                    .await?
                {
                    continue;
                }
                let bypass = self.bypass.is_on(execution.session);
                let data = self.sandbox.data_dir();
                crate::draft::settle(&self.store, data, execution.run, bypass).await?;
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

    async fn batch(&self, execution: &Execution, batch: Batch) -> Result<(), RunError> {
        let limit = output_limit(&execution.config);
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
        self.refresh(execution).await?;
        let mut requests = Vec::with_capacity(segment.len());
        for pending in &segment {
            let known = Tool::named(&pending.call.name);
            let mut request = ToolRequest {
                call: pending.call.clone(),
                tool: known.map(Tool::name),
                // An unregistered name is never run, so replaying it can do nothing.
                effect: known.map_or(Effect::Pure, Tool::effect),
                refusal: pending.excess.then(excess),
                edit: None,
            };
            if !pending.excess && known.is_some_and(Tool::edits) {
                self.propose(execution, invocation, &mut request).await?;
            }
            requests.push(request);
        }
        let gates = self
            .read(execution, move |db, e| {
                for request in &mut requests {
                    if request.refusal.is_none() && request.tool == Some(Tool::Delegate.name()) {
                        request.refusal = db.unaskable(e, &request.call)?;
                    }
                }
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
            }
        }
        match ready.first().map(|(_, call)| Tool::named(&call.name)) {
            Some(Some(Tool::EditFile | Tool::CreateFile | Tool::RemoveFile)) => {
                for (operation, call) in ready {
                    self.edit(execution, operation, &call).await?;
                }
            }
            Some(Some(Tool::RunCommand)) => {
                for (operation, call) in ready {
                    self.command(execution, operation, &call).await?;
                }
            }
            Some(Some(Tool::NoteDecision)) => {
                for (operation, call) in ready {
                    self.note(execution, operation, &call).await?;
                }
            }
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
        let room = turn_room(execution);
        let mut shown = 0;
        let mut ran = Vec::new();
        loop {
            while running.len() < self.governor.tool_width() {
                let Some((operation, call)) = waiting.next() else {
                    break;
                };
                self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
                let governor = Arc::clone(&self.governor);
                if let Some(tool @ (Tool::WebSearch | Tool::WebFetch)) = Tool::named(&call.name) {
                    let browse = self.browse(execution.run, tool, &call).await?;
                    running.spawn(async move {
                        let outcome = browse.run(limit).await;
                        (operation, call, outcome)
                    });
                    continue;
                }
                let sandbox = self.files(execution.run).await?;
                running.spawn(async move {
                    let ran = call.clone();
                    let outcome = governor
                        .run_tool(TOOL_TIMEOUT, move || tool::execute(&sandbox, &ran, limit))
                        .await
                        .and_then(|outcome| outcome);
                    (operation, call, outcome)
                });
            }
            let next = if ran.is_empty() {
                running.join_next().await
            } else {
                tokio::time::timeout(GATHER, running.join_next())
                    .await
                    .unwrap_or_default()
            };
            if let Some(done) = next {
                let (operation, call, outcome) =
                    done.map_err(|error| RunError::Failed(format!("tool crashed: {error}")))?;
                let outcome = outcome.and_then(|output| {
                    if shown > 0 && shown + output.len() > room {
                        return Err(overfull());
                    }
                    shown += output.len();
                    Ok(output)
                });
                let succeeded = outcome.is_ok();
                let output = self.clean(&outcome.unwrap_or_else(|error| format!("error: {error}")));
                ran.push((operation, call, succeeded, output));
                if !running.is_empty() || waiting.len() > 0 {
                    continue;
                }
            }
            if ran.is_empty() {
                return Ok(());
            }
            self.record(execution, std::mem::take(&mut ran)).await?;
        }
    }

    async fn record(
        &self,
        execution: &Execution,
        ran: Vec<(OperationId, ToolCall, bool, String)>,
    ) -> Result<(), RunError> {
        let finished: Vec<_> = ran
            .iter()
            .map(|(operation, call, succeeded, output)| {
                (*operation, call.id.clone(), *succeeded, output.clone())
            })
            .collect();
        self.read(execution, move |db, e| db.finish_tools(e, &finished))
            .await?;
        for (_, call, succeeded, _) in ran {
            let status = if succeeded {
                ToolStatus::Succeeded
            } else {
                ToolStatus::Failed
            };
            self.publish_tool(execution.run, &call.summary(), status);
        }
        Ok(())
    }

    async fn browse(&self, run: RunId, tool: Tool, call: &ToolCall) -> Result<Browse, RunError> {
        let (service, browsed, (read, typed)) = self
            .store
            .call(move |db| {
                let service = db.web_search_service()?;
                Ok((service, db.browsed(run)?, db.sent_context(run)?))
            })
            .await?;
        let search = tool == Tool::WebSearch;
        let name = if search { "query" } else { "url" };
        let text = call.arguments.get(name).and_then(|value| value.as_str());
        let text = text.unwrap_or_default().to_owned();
        let given = !search
            && crate::web::same(&text).is_some_and(|address| browsed.given.contains(&address));
        let mut keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        keys.extend(env_secrets());
        let sandbox = self.files(run).await?;
        let refused = tokio::task::spawn_blocking(move || {
            let out = Outgoing {
                text: &text,
                search,
                given,
                keys: &keys,
                read: &read,
                typed: &typed,
            };
            guard::refusal(&out, |form| sandbox.hides(form))
        })
        .await
        .map_err(|error| RunError::Failed(format!("tool crashed: {error}")))?;
        Ok(Browse {
            refused,
            web: Arc::clone(&self.web),
            search: service.map(|service| crate::web::Search::parse(&service, tavily_key())),
            browsed,
            tool,
            arguments: call.arguments.clone(),
        })
    }

    async fn refresh(&self, execution: &Execution) -> Result<(), RunError> {
        let held = self.read(execution, |db, e| db.draft_layer(e.run)).await?;
        self.sandbox.layer().reset(held);
        Ok(())
    }

    async fn files(&self, run: RunId) -> Result<Sandbox, RunError> {
        let allowed = self.store.call(move |db| db.allowed_for(run)).await?;
        Ok(self.sandbox.allowing(allowed))
    }

    async fn attach(&self, execution: &Execution) -> Result<(), RunError> {
        let unread = self
            .read(execution, |db, e| db.unread_attachments(e))
            .await?;
        if unread.references.is_empty() && unread.unfinished.is_none() {
            return Ok(());
        }
        let limit = output_limit(&execution.config);
        let sandbox = self.files(execution.run).await?;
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
        let limit = output_limit(&execution.config);
        let sandbox = self.files(execution.run).await?;
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let checked: Vec<RunId> = earlier.iter().map(|(run, _)| *run).collect();
        let stale = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                let mut known = std::collections::HashMap::new();
                earlier
                    .into_iter()
                    .filter(|(_, seen)| {
                        seen.iter().any(|observed| {
                            let key = (
                                observed.tool.clone(),
                                observed.arguments.clone(),
                                observed.before.clone(),
                                observed.edited.clone(),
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

    async fn recheck_notes(&self, execution: &Execution) -> Result<(), RunError> {
        let run = execution.run;
        let sources = self
            .read(execution, move |db, _| db.note_sources(run))
            .await?;
        if sources.is_empty() {
            return Ok(());
        }
        let sandbox = self.files(execution.run).await?;
        let changed = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || moved(&sandbox, &sources))
            .await;
        if let Ok(changed) = changed
            && !changed.is_empty()
        {
            self.read(execution, move |db, _| db.set_stale(&changed))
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
        let limit = output_limit(&execution.config);
        let sandbox = self.files(execution.run).await?;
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
                self.read(execution, move |db, e| db.delegate(e, operation, &request))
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
        if call.starts_with(Tool::NoteDecision.name()) {
            return;
        }
        let call = call.to_owned();
        self.hub.publish(run, Update::Tool { call, status });
    }

    /// Keeps the provider key out of history, prompts and clients.
    fn clean(&self, text: &str) -> String {
        redact(text, self.key.iter().map(Secret::expose))
    }
}

fn changed(sandbox: &Sandbox, keys: &[String], observed: &Observed, limit: usize) -> bool {
    let call = ToolCall {
        id: String::new(),
        name: observed.tool.clone(),
        arguments: serde_json::from_str(&observed.arguments).unwrap_or_default(),
        origin: None,
        extra: None,
    };
    if !crate::kept::reachable(sandbox, &observed.tool, &observed.arguments) {
        return false;
    }
    let now = tool::execute(sandbox, &call, limit);
    let now = now.unwrap_or_else(|error| format!("error: {error}"));
    let now = redact(&now, keys.iter().map(String::as_str));
    let own = observed
        .edited
        .iter()
        .map(|edit| (&*edit.path, &*edit.after));
    let seen = (&*observed.before, &*now);
    !crate::kept::same_but_for(sandbox, &observed.tool, &observed.arguments, seen, own)
}

/// Delegation lists exactly the agents that can be asked.
fn spec(tool: Tool, delegates: &[AgentName], coordinates: bool) -> ToolSpec {
    let mut spec = tool.spec();
    if tool == Tool::Delegate && coordinates {
        spec.parameters["properties"]["requirements"] = serde_json::json!({
            "type": "array", "items": { "type": "string" },
            "description": "ids of the requirements the helper takes on" });
    }
    if tool == Tool::Delegate {
        let names: Vec<&str> = delegates
            .iter()
            .take(MAX_NAMED)
            .map(AgentName::as_str)
            .collect();
        let agent = &mut spec.parameters["properties"]["agent"];
        if delegates.len() > MAX_NAMED {
            agent["description"] = format!(
                "The name of one of {} agents, such as {}",
                delegates.len(),
                names.join(", ")
            )
            .into();
        } else {
            agent["enum"] = names.into();
        }
    }
    spec
}

fn failed<T>(reason: String) -> Result<T, RunError> {
    Err(RunError::Failed(reason))
}

pub(crate) fn output_limit(config: &crate::storage::RunConfig) -> usize {
    let (context, output) = config.model.token_limits();
    let input_bytes = context.saturating_sub(output) as usize * 3;
    (input_bytes / 3).clamp(1024, MAX_TOOL_OUTPUT)
}

struct Pending {
    call: ToolCall,
    excess: bool,
}

const SEARCHES: usize = 8;
const PAGES: usize = 20;

fn env_secrets() -> impl Iterator<Item = String> {
    std::env::vars_os().filter_map(|(name, value)| {
        let name = name.to_str()?.to_ascii_uppercase();
        let secret = ["KEY", "TOKEN", "SECRET", "PASSW"]
            .iter()
            .any(|mark| name.contains(mark));
        value.into_string().ok().filter(|v| secret && v.len() >= 8)
    })
}

struct Browse {
    refused: Option<&'static str>,
    web: Arc<Web>,
    search: Option<Result<Search, &'static str>>,
    browsed: Browsed,
    tool: Tool,
    arguments: serde_json::Value,
}

impl Browse {
    async fn run(self, limit: usize) -> Result<String, String> {
        let not_sent = |why: &str| format!("{NOT_SENT}{why}");
        if let Some(why) = self.refused {
            return Err(not_sent(why));
        }
        let text = |name: &str| self.arguments.get(name).and_then(|value| value.as_str());
        let search = self.search.as_ref().map(Result::as_ref).transpose();
        let search = search.map_err(|why| not_sent(why))?;
        let limit = limit.min(PAGE_SHOWN);
        let output = if self.tool == Tool::WebSearch {
            if self.browsed.searches > SEARCHES {
                return Err(not_sent("this task has searched enough; use what it found"));
            }
            let query = text("query").ok_or_else(|| not_sent("`query` is required"))?;
            let search = search.ok_or_else(|| not_sent("web search is not set up"))?;
            self.web.search(search, query).await?
        } else {
            if self.browsed.pages > PAGES {
                return Err(not_sent("this task has read enough pages"));
            }
            let url = text("url").ok_or_else(|| not_sent("`url` is required"))?;
            if !self.browsed.allows(url) {
                return Err(not_sent("this address was not approved"));
            }
            let from = self.arguments.get("from").and_then(|from| from.as_u64());
            let from = from
                .and_then(|from| usize::try_from(from).ok())
                .unwrap_or(0);
            self.web.page(url, search, from).await?
        };
        Ok(clip(output, limit))
    }
}

pub(crate) fn tavily_key() -> Option<Secret> {
    std::env::var("TAVILY_API_KEY")
        .ok()
        .filter(|key| !key.is_empty())
        .map(Secret::new)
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
                    | Tool::NoteDecision
                    | Tool::EditFile
                    | Tool::CreateFile
                    | Tool::RemoveFile
                    | Tool::RunCommand
            )
        )
}

fn turn_room(execution: &Execution) -> usize {
    let (context, output) = execution.config.model.token_limits();
    context.saturating_sub(output) as usize * 3 / 2
}

fn overfull() -> String {
    format!(
        "{EXCESS_CALLS}: this result does not fit beside the others from this step; use those \
         first, then ask again for this one"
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
fn shorten_id(id: &mut String) {
    if id.len() > LONG_ID {
        let digest = Sha256::digest(id.as_bytes());
        *id = digest[..4]
            .iter()
            .fold("c".to_owned(), |text, byte| format!("{text}{byte:02x}"));
    }
}

#[cfg(test)]
mod tests;
