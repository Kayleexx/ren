//! Agent actors. An agent has one only while it has work; at rest it costs nothing.
//!
//! An actor asks storage what to do, waits for a place from the resource governor, claims the
//! run and keeps the claim alive while it executes. Wake-ups are hints: storage decides.

use crate::{
    agent::{Inner, key_for, load_mock, lock},
    gate::ServerGate,
    harness::{Harness, RunError},
    model::{AnthropicModel, ChatGptModel, ClaudeCodeModel, OpenAiModel, Provider},
    resource::Admission,
    secret::Secret,
    storage::{Database, Execution, LEASE, Next, StorageError, backup},
    tool::Sandbox,
};
use protocol::{
    AgentId, Erased, ErrorKind, ModelSettings, RunId, ServerKind, Update, state::RunState,
};
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, time};

const CLOCK: Duration = Duration::from_millis(500);
const REPLY_SAVED_EVERY: Duration = Duration::from_secs(1);
const FAILURE_PAUSE: Duration = Duration::from_secs(2);
const SETTLED_IN: Duration = Duration::from_secs(60);

pub(crate) struct Connected {
    pub provider: Provider,
    pub key: Option<Secret>,
    pub use_tools: bool,
    pub gate: Arc<ServerGate>,
    /// A real model on this machine, which shares its memory with everything else.
    pub local: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Actor {
    wake: Notify,
    asked: Notify,
    /// Set by every wake-up, so one arriving while the actor decides to rest is not lost.
    again: AtomicBool,
}

/// The agents that currently have an actor.
#[derive(Debug, Default)]
pub(crate) struct Registry(Mutex<HashMap<AgentId, Arc<Actor>>>);

impl Registry {
    /// Wakes the agent's actor, returning a new one if the agent had none.
    fn wake(&self, agent: AgentId) -> Option<Arc<Actor>> {
        let mut actors = lock(&self.0);
        let existing = actors.get(&agent).cloned();
        let actor = existing.clone().unwrap_or_default();
        actor.again.store(true, Ordering::SeqCst);
        actor.wake.notify_one();
        if existing.is_some() {
            return None;
        }
        actors.insert(agent, Arc::clone(&actor));
        Some(actor)
    }

    /// Unloads the actor unless it was woken since it last looked for work.
    fn rest(&self, agent: AgentId, actor: &Actor) -> bool {
        let mut actors = lock(&self.0);
        if actor.again.load(Ordering::SeqCst) {
            return false;
        }
        actors.remove(&agent);
        true
    }

    fn asked(&self, agent: AgentId) {
        if let Some(actor) = lock(&self.0).get(&agent) {
            actor.asked.notify_one();
        }
    }

    fn remove(&self, agent: AgentId) {
        lock(&self.0).remove(&agent);
    }

    pub(crate) fn len(&self) -> usize {
        lock(&self.0).len()
    }
}

impl Inner {
    pub(crate) fn asked(self: &Arc<Self>, agent: AgentId) {
        self.wake(agent);
        self.actors.asked(agent);
    }

    pub(crate) fn wake(self: &Arc<Self>, agent: AgentId) {
        let Some(actor) = self.actors.wake(agent) else {
            return;
        };
        let inner = Arc::clone(self);
        // Supervised: an actor that dies is replaced, and its claim runs out by itself.
        self.tasks.spawn(async move {
            let running = tokio::spawn(Arc::clone(&inner).actor(agent, actor));
            if let Err(error) = running.await {
                tracing::error!(%error, "an agent stopped unexpectedly; restarting it");
                inner.actors.remove(agent);
                tokio::select! {
                    () = inner.shutdown.cancelled() => {}
                    () = time::sleep(FAILURE_PAUSE) => inner.wake(agent),
                }
            }
        });
    }

    async fn actor(self: Arc<Self>, agent: AgentId, actor: Arc<Actor>) {
        while !self.shutdown.is_cancelled() {
            actor.again.store(false, Ordering::SeqCst);
            let outcome = match self.store.call(move |db| db.next_run(agent)).await {
                Ok(Next::Run(run)) => self.admit_and_execute(run, &actor.asked).await,
                Ok(Next::Leased(left)) => {
                    tokio::select! {
                        () = self.shutdown.cancelled() => return,
                        () = actor.wake.notified() => {}
                        () = time::sleep(left) => {}
                    }
                    Ok(())
                }
                Ok(Next::Idle) => {
                    if !self.actors.rest(agent, &actor) {
                        continue;
                    }
                    if let Err(error) = self.store.call(move |db| db.rest(agent)).await {
                        tracing::warn!(%error, "could not mark an agent as resting");
                    }
                    return;
                }
                Err(error) => Err(error),
            };
            if let Err(error) = outcome {
                tracing::error!(%error, "agent could not make progress");
                tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    () = time::sleep(FAILURE_PAUSE) => {}
                }
            }
        }
    }

    async fn admit_and_execute(
        self: &Arc<Self>,
        run: RunId,
        woken: &Notify,
    ) -> Result<(), StorageError> {
        // Taken before ownership, so a cancel can never slip between the two.
        let cancel = self.hub.token(run);
        let mut waited = false;
        let blocked = |reason: &str| {
            waited = true;
            let reason = Some(reason.to_owned());
            self.hub.publish(run, Update::Waiting { reason });
        };
        let admission = tokio::select! {
            biased;
            // Shutdown, or the queued run was cancelled while waiting.
            () = cancel.cancelled() => {
                self.hub.forget(run);
                return Ok(());
            }
            admission = self.governor.admit(blocked) => admission,
        };
        if waited {
            self.hub.publish(run, Update::Waiting { reason: None });
        }
        self.execute(run, &admission, woken).await
    }

    async fn execute(
        self: &Arc<Self>,
        run: RunId,
        admission: &Admission<'_>,
        woken: &Notify,
    ) -> Result<(), StorageError> {
        let cancel = self.hub.token(run);
        if let Some(execution) = self.store.call(move |db| db.claim(run)).await? {
            let failure = tokio::select! {
                biased;
                // Whoever cancelled has recorded the outcome; on shutdown the run is resumed.
                () = cancel.cancelled() => {
                    self.hub.forget(run);
                    return Ok(());
                }
                // The claim was lost, so nothing more from this execution may be written.
                () = self.keep_alive(&execution) => None,
                result = self.within_time(run, self.drive(&execution, admission, woken)) => match result? {
                    Some(Ok(()) | Err(RunError::Storage(StorageError::Superseded))) => None,
                    Some(Err(error)) => Some(error.to_string()),
                    None => {
                        let ended = execution.clone();
                        match self.store.call(move |db| db.out_of_time(&ended)).await {
                            Ok(()) | Err(StorageError::Superseded) => None,
                            Err(error) => return Err(error),
                        }
                    }
                },
            };
            if let Some(reason) = failure {
                let failed = self
                    .store
                    .call(move |db| db.fail(&execution, &reason))
                    .await;
                match failed {
                    Ok(()) | Err(StorageError::Superseded) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        self.settle().await
    }

    async fn within_time<T>(
        &self,
        run: RunId,
        work: impl Future<Output = T>,
    ) -> Result<Option<T>, StorageError> {
        tokio::pin!(work);
        loop {
            let left = self.store.call(move |db| db.time_left(run)).await?;
            if left.is_zero() {
                return Ok(None);
            }
            if let Ok(done) = time::timeout(left.max(CLOCK), &mut work).await {
                return Ok(Some(done));
            }
        }
    }

    /// Renews the claim until it can no longer be renewed.
    async fn keep_alive(&self, execution: &Execution) {
        loop {
            time::sleep(LEASE / 3).await;
            let owned = execution.clone();
            match self.store.call(move |db| db.heartbeat(&owned)).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "could not renew a claim");
                    return;
                }
            }
        }
    }

    pub(crate) async fn reply_saver(self: Arc<Self>) {
        loop {
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                () = self.hub.written.notified() => {}
            }
            self.hub.save(&self.store).await;
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                () = time::sleep(REPLY_SAVED_EVERY) => {}
            }
        }
    }

    pub(crate) async fn keep_backups(self: Arc<Self>) {
        let path = self.data_dir.join("ren.db");
        let mut changes = self.store.changes();
        let mut erased = self.store.call(|db| db.erased()).await.unwrap_or(false);
        let mut wait = SETTLED_IN;
        loop {
            if !std::mem::take(&mut erased) {
                tokio::select! {
                    () = self.shutdown.cancelled() => return,
                    () = time::sleep(wait) => {}
                }
                wait = backup::wait(&path);
                if !wait.is_zero() {
                    continue;
                }
                changes.borrow_and_update();
                let place = path.clone();
                let unsaved = self
                    .store
                    .call(move |db| Ok(db.erased()? || db.unsaved(&place)?))
                    .await;
                if !unsaved.unwrap_or(true) {
                    tokio::select! {
                        () = self.shutdown.cancelled() => return,
                        changed = changes.changed() => if changed.is_err() { return },
                    }
                    continue;
                }
            }
            wait = match self.back_up().await {
                Ok(true) => backup::EVERY,
                Ok(false) => SETTLED_IN,
                Err(error) => {
                    tracing::warn!(%error, "could not back up the database");
                    backup::EVERY
                }
            };
        }
    }

    pub(crate) async fn back_up(&self) -> Result<bool, StorageError> {
        let _turn = self.backing_up.lock().await;
        self.snapshot(true).await
    }

    async fn snapshot(&self, yields: bool) -> Result<bool, StorageError> {
        let path = self.data_dir.join("ren.db");
        let alone = self
            .store
            .call(|db| {
                let erased = db.erased()?;
                if erased {
                    db.compact()?;
                }
                Ok(erased)
            })
            .await?;
        let (shutdown, erasing) = (self.shutdown.clone(), Arc::clone(&self.erasing));
        let stop = move || shutdown.is_cancelled() || yields && erasing.load(Ordering::SeqCst) > 0;
        let kept = tokio::task::spawn_blocking(move || {
            let Some(taken) = backup::take(&path, stop)? else {
                return Ok(false);
            };
            backup::keep(&taken, alone).map(|()| true)
        })
        .await
        .map_err(|_| StorageError::Closed)??;
        if kept && alone {
            self.store.call(|db| db.settled()).await?;
        }
        Ok(kept)
    }

    pub(crate) async fn erase(
        self: &Arc<Self>,
        change: impl FnOnce(&mut Database) -> Result<u32, StorageError> + Send + 'static,
    ) -> Result<Erased, StorageError> {
        self.erasing.fetch_add(1, Ordering::SeqCst);
        let _turn = self.backing_up.lock().await;
        self.erasing.fetch_sub(1, Ordering::SeqCst);
        let notes = self.store.call(change).await?;
        self.settle().await?;
        let left = match self.snapshot(false).await {
            Ok(true) => None,
            Ok(false) => Some("Ren is closing".to_owned()),
            Err(error) => {
                tracing::warn!(%error, "older backups still hold what was deleted");
                Some(error.to_string())
            }
        };
        Ok(Erased { notes, left })
    }

    /// Brings memory in line with storage after a change: stops what ended, tells followers what
    /// needs them, and wakes agents that now have work. Safe to call at any time.
    pub(crate) async fn settle(self: &Arc<Self>) -> Result<(), StorageError> {
        self.hub.save(&self.store).await;
        let live = self.hub.runs();
        let (changed, gone) = self
            .store
            .call(move |db: &mut Database| {
                let (mut changed, mut gone) = (Vec::new(), Vec::new());
                for run in live {
                    if db.is_busy(run)? {
                        continue;
                    }
                    let view = match db.run(run) {
                        Ok(view) => view,
                        Err(StorageError::Rejected {
                            kind: ErrorKind::NotFound,
                            ..
                        }) => {
                            gone.push(run);
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    if crate::storage::is_terminal(view.status) {
                        changed.push((view, None));
                    } else if view.status == RunState::Waiting && db.needs_user(run)? {
                        let stopped = db
                            .objective(run)?
                            .filter(|o| o.run == run)
                            .and_then(|o| o.stop);
                        changed.push((view, Some(stopped)));
                    }
                }
                Ok((changed, gone))
            })
            .await?;
        gone.into_iter().for_each(|run| self.hub.forget(run));
        for (view, blocked) in changed {
            if let Some(stopped) = blocked {
                let reason = match stopped {
                    Some(stop) => format!("goal {}", stop.explain()),
                    None => "waiting for your answer".to_owned(),
                };
                self.hub.publish(view.id, Update::Blocked { reason });
            } else {
                self.hub.cancel(view.id);
                self.hub.finish(view);
            }
        }
        let (working, resumed) = self
            .store
            .call(|db| Ok((db.agents_with_work()?, db.agents_resumed()?)))
            .await?;
        for agent in working {
            self.wake(agent);
        }
        for agent in resumed {
            self.asked(agent);
        }
        Ok(())
    }

    /// The provider for `model`, and the limit every user of that server shares.
    pub(crate) async fn provider(&self, model: &ModelSettings) -> Result<Connected, String> {
        let key = match model.uses_plan() {
            true => None,
            false => key_for(model).await?,
        };
        let (provider, use_tools, server, name) = match model {
            ModelSettings::Mock { script } => {
                let mock = load_mock(script)?;
                let name = script.display().to_string();
                (Provider::Mock(mock), true, "mock".to_owned(), name)
            }
            ModelSettings::OpenaiCompatible {
                name,
                endpoint,
                tools,
                streaming,
                server,
                keep_alive_secs,
                sign_in,
                ..
            } => {
                let provider = if *server == ServerKind::Anthropic {
                    Provider::Anthropic(AnthropicModel {
                        client: self.client.clone(),
                        endpoint: endpoint.clone(),
                        name: name.as_str().to_owned(),
                        key: key.clone(),
                    })
                } else if *server == ServerKind::ClaudeCode {
                    Provider::ClaudeCode(ClaudeCodeModel {
                        program: ClaudeCodeModel::PROGRAM.into(),
                        data_dir: self.data_dir.clone(),
                        name: name.as_str().to_owned(),
                        sign_in: *sign_in,
                    })
                } else if model.uses_plan() {
                    Provider::ChatGpt(ChatGptModel {
                        client: self.client.clone(),
                        plan: Arc::clone(&self.plan),
                        name: name.as_str().to_owned(),
                    })
                } else {
                    Provider::OpenAi(OpenAiModel {
                        client: self.client.clone(),
                        endpoint: endpoint.clone(),
                        name: name.as_str().to_owned(),
                        key: key.clone(),
                        streaming: *streaming,
                        server: *server,
                        keep_alive_secs: *keep_alive_secs,
                    })
                };
                (provider, *tools, model.place(), name.as_str().to_owned())
            }
        };
        // Every server on this machine shares its memory, so they share one limit.
        let shared = model.is_local();
        let (gate, fresh) =
            self.gates
                .of(&server, key.as_ref(), &name, model.concurrency(), shared);
        if fresh {
            let id = gate.id.clone();
            let refused = self.store.call(move |db| db.refusal(&id)).await;
            if let Some((reason, left)) = refused.map_err(|error| error.to_string())? {
                gate.restore(&reason, left);
            }
        }
        Ok(Connected {
            provider,
            key,
            use_tools,
            gate,
            local: matches!(model, ModelSettings::OpenaiCompatible { .. }) && model.is_local(),
        })
    }

    async fn drive(
        &self,
        execution: &Execution,
        admission: &Admission<'_>,
        woken: &Notify,
    ) -> Result<(), RunError> {
        let connected = self
            .provider(&execution.config.model)
            .await
            .map_err(RunError::Failed)?;
        let run = execution.run;
        let drafted = self
            .store
            .call(move |db| db.draft_layer(run))
            .await
            .map_err(|error| RunError::Failed(error.to_string()))?;
        let harness = Harness {
            store: self.store.clone(),
            hub: Arc::clone(&self.hub),
            provider: connected.provider,
            key: connected.key,
            sandbox: Sandbox::new(execution.config.root.clone(), self.data_dir.clone())
                .layered(drafted),
            gate: connected.gate,
            use_tools: connected.use_tools,
            governor: Arc::clone(&self.governor),
            local_model: connected.local,
            silence: Duration::from_millis(self.silence.load(Ordering::Relaxed)),
            stuck_after: Duration::from_millis(self.stuck_after.load(Ordering::Relaxed)),
            patience: Duration::from_millis(self.patience.load(Ordering::Relaxed)),
            admission,
            woken,
            web: Arc::clone(&self.web),
            bypass: Arc::clone(&self.bypass),
        };
        harness.drive(execution).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_wake_during_the_decision_to_rest_keeps_the_actor() {
        let registry = Registry::default();
        let agent = AgentId::new(Uuid::from_u128(1));
        let Some(actor) = registry.wake(agent) else {
            return assert!(registry.len() == 1, "no actor was created");
        };
        // The actor looked and found nothing, then a message arrived before it rested.
        actor.again.store(false, Ordering::SeqCst);
        assert!(registry.wake(agent).is_none(), "one actor per agent");
        assert!(!registry.rest(agent, &actor));
        actor.again.store(false, Ordering::SeqCst);
        assert!(registry.rest(agent, &actor));
        assert_eq!(registry.len(), 0);
        // After resting, the next message gets a fresh actor.
        assert!(registry.wake(agent).is_some());
    }
}
