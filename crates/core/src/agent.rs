//! Agent actors and the request service the daemon exposes.
//!
//! Each agent with work has one actor that executes its runs one at a time. Wake-ups are only an
//! optimization: an actor always asks storage what to do next.

use crate::{
    config::resolve_secret,
    credential,
    harness::{Harness, RunError},
    live::Hub,
    model::{AnthropicModel, MockModel, OpenAiModel, Provider, catalog, local, remote},
    resource::{self, Governor},
    secret::Secret,
    storage::{Database, Execution, StorageError, Store},
    tool::Sandbox,
};
use protocol::{
    AgentId, Endpoint, EnvVarName, ErrorBody, ErrorKind, ModelSettings, Request, RequestId,
    Response, RunId, ServerKind, Update,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore, broadcast, mpsc},
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const RUN_DEADLINE: Duration = Duration::from_secs(20 * 60);
const FAILURE_PAUSE: Duration = Duration::from_secs(2);

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("cannot create the HTTP client: {0}")]
    Http(#[from] reqwest::Error),
}

#[derive(Clone, Debug)]
pub struct Runtime {
    inner: Arc<Inner>,
}

#[derive(Debug)]
struct Inner {
    store: Store,
    hub: Arc<Hub>,
    actors: Mutex<HashMap<AgentId, Arc<Notify>>>,
    tasks: TaskTracker,
    shutdown: CancellationToken,
    governor: Arc<Governor>,
    model_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    client: reqwest::Client,
    data_dir: PathBuf,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn refuse(kind: ErrorKind, message: impl ToString) -> ErrorBody {
    ErrorBody {
        kind,
        message: message.to_string(),
    }
}

fn storage_error(error: StorageError) -> ErrorBody {
    match error {
        StorageError::Rejected { kind, message } => refuse(kind, message),
        other => refuse(ErrorKind::Storage, other),
    }
}

impl Runtime {
    /// Recovers unfinished work and begins executing it.
    pub async fn start(store: Store, data_dir: PathBuf) -> Result<Self, StartError> {
        let shutdown = CancellationToken::new();
        let runtime = Self {
            inner: Arc::new(Inner {
                store,
                hub: Arc::new(Hub::new(shutdown.clone())),
                actors: Mutex::default(),
                tasks: TaskTracker::new(),
                shutdown,
                governor: Arc::new(Governor::new(resource::sample)),
                model_slots: Mutex::default(),
                client: local::client()?,
                data_dir,
            }),
        };
        for agent in runtime.inner.store.call(Database::agents_with_work).await? {
            runtime.wake(agent);
        }
        Ok(runtime)
    }

    /// Stops executing. Unfinished runs stay recorded and resume on the next start.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
    }

    fn wake(&self, agent: AgentId) {
        let mut actors = lock(&self.inner.actors);
        let notify = actors.entry(agent).or_insert_with(|| {
            let notify = Arc::new(Notify::new());
            let inner = Arc::clone(&self.inner);
            let wake = Arc::clone(&notify);
            self.inner.tasks.spawn(inner.actor(agent, wake));
            notify
        });
        notify.notify_one();
    }

    /// Handles every request except `Status` and `Follow`, which belong to the connection.
    pub async fn handle(
        &self,
        request_id: RequestId,
        request: Request,
    ) -> Result<Response, ErrorBody> {
        let store = &self.inner.store;
        let response = match request {
            Request::Status | Request::Follow { .. } | Request::Pull { .. } => {
                return Err(refuse(ErrorKind::Protocol, "not a service request"));
            }
            // The connection that asked stops the process once it has replied.
            Request::Shutdown => Response::Stopping(
                store
                    .call(|db| db.unfinished_runs())
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Watch { after } => {
                let mut changes = store.changes();
                tokio::select! {
                    () = self.inner.shutdown.cancelled() => {
                        return Err(refuse(ErrorKind::ShuttingDown, "the daemon is stopping"));
                    }
                    changed = changes.wait_for(|cursor| *cursor > after) => match changed {
                        Ok(cursor) => Response::Changed(*cursor),
                        Err(_) => return Err(refuse(ErrorKind::Storage, "storage stopped")),
                    },
                }
            }
            Request::Discover { refresh } => {
                if refresh {
                    catalog::refresh(&self.inner.client, &self.inner.data_dir)
                        .await
                        .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?;
                }
                let offers = local::offers(&self.inner.client, &self.inner.data_dir).await;
                Response::Discovered(offers)
            }
            Request::Models { provider, refresh } => {
                let unavailable = |e: String| refuse(ErrorKind::ModelUnavailable, e);
                let key = key(
                    &provider.endpoint,
                    provider.api_key_env.as_ref(),
                    provider.stored_key,
                )
                .await
                .map_err(unavailable)?;
                let list = remote::list(
                    &self.inner.client,
                    &provider,
                    key.as_ref(),
                    &self.inner.data_dir,
                    refresh,
                )
                .await
                .map_err(|e| unavailable(e.to_string()))?;
                Response::Models(list)
            }
            Request::Probe { model } => {
                model
                    .validate()
                    .map_err(|e| refuse(ErrorKind::InvalidInput, e))?;
                let key = key_for(&model)
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?;
                let report = local::verify(&self.inner.client, &model, key, &self.inner.data_dir)
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?;
                Response::Probed(report)
            }
            Request::Setup {
                root,
                model,
                make_default,
            } => {
                let root =
                    check_setup(&root, &model).map_err(|e| refuse(ErrorKind::InvalidInput, e))?;
                let view = store
                    .call(move |db| db.setup(&root, &model, make_default))
                    .await
                    .map_err(storage_error)?;
                Response::Workspace(view)
            }
            Request::Resolve {
                directory,
                explicit,
            } => Response::Workspace(
                store
                    .call(move |db| db.resolve(&directory, explicit))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::CreateAgent {
                workspace,
                name,
                purpose,
            } => Response::Agent(
                store
                    .call(move |db| db.create_agent(workspace, &name, &purpose, request_id))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::ListAgents { workspace } => Response::Agents(
                store
                    .call(move |db| db.list_agents(workspace))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Submit {
                workspace,
                agent,
                text,
            } => {
                if resource::disk_is_low(&self.inner.data_dir) {
                    return Err(refuse(
                        ErrorKind::Storage,
                        "less than 100 MiB free where Ren keeps its data; free space and retry",
                    ));
                }
                let (run, agent) = store
                    .call(move |db| db.submit(workspace, &agent, &text, request_id))
                    .await
                    .map_err(storage_error)?;
                self.wake(agent);
                Response::Accepted(run)
            }
            Request::Cancel { run } => {
                let view = store
                    .call(move |db| db.cancel(run))
                    .await
                    .map_err(storage_error)?;
                self.inner.hub.cancel(run);
                self.inner.hub.finish(view.clone());
                Response::Run(view)
            }
            Request::ListRuns { workspace, limit } => Response::Runs(
                store
                    .call(move |db| db.list_runs(workspace, limit))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Conversation { workspace, agent } => Response::Conversation(
                store
                    .call(move |db| db.conversation(workspace, &agent))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::NewSession { workspace, agent } => {
                store
                    .call(move |db| db.new_session(workspace, &agent))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
        };
        Ok(response)
    }

    /// Downloads a model, reporting progress. Dropping the receiver cancels it.
    pub fn pull(&self, model: String) -> mpsc::Receiver<Result<Response, ErrorBody>> {
        let (updates, receiver) = mpsc::channel(8);
        let inner = Arc::clone(&self.inner);
        self.inner.tasks.spawn(async move {
            let progress = updates.clone();
            let mut last = 0;
            let download = local::pull(&inner.client, &inner.data_dir, &model, |p| {
                // Whole percents only, and a slow client just misses some.
                let percent = p.completed.saturating_mul(100) / p.total.max(1);
                if percent != last {
                    last = percent;
                    let _ = progress.try_send(Ok(Response::Pulling(p)));
                }
            });
            let outcome = tokio::select! {
                outcome = download => outcome,
                () = updates.closed() => return,
                () = inner.shutdown.cancelled() => return,
            };
            let last = outcome
                .map(|()| Response::Done)
                .map_err(|e| refuse(ErrorKind::ModelUnavailable, e));
            // A client that left needs no answer.
            let _ = updates.send(last).await;
        });
        receiver
    }

    /// Live updates of a run, ending with `Finished`.
    pub async fn follow(&self, run: RunId) -> Result<Follow, ErrorBody> {
        // Subscribe before reading, so a run finishing in between is not missed.
        let (missed, updates) = self.inner.hub.subscribe(run);
        let view = self
            .inner
            .store
            .call(move |db| db.run(run))
            .await
            .map_err(storage_error);
        let mut follow = Follow {
            runtime: self.clone(),
            run,
            updates,
            queued: Vec::new(),
            done: false,
        };
        match view {
            Ok(view) if crate::storage::is_terminal(view.status) => {
                self.inner.hub.forget(run);
                follow.queued.push(Update::Finished { run: view });
            }
            Ok(_) => follow.queued.extend(missed),
            Err(error) => {
                self.inner.hub.forget(run);
                return Err(error);
            }
        }
        Ok(follow)
    }
}

#[derive(Debug)]
pub struct Follow {
    runtime: Runtime,
    run: RunId,
    updates: broadcast::Receiver<Update>,
    queued: Vec<Update>,
    done: bool,
}

impl Follow {
    /// `None` after `Finished`, or when the daemon is stopping.
    pub async fn next(&mut self) -> Option<Update> {
        if self.done {
            return None;
        }
        let update = match self.queued.pop() {
            Some(update) => update,
            None => tokio::select! {
                () = self.runtime.inner.shutdown.cancelled() => return None,
                received = self.updates.recv() => match received {
                    Ok(update) => update,
                    Err(broadcast::error::RecvError::Lagged(_)) => self.resync().await?,
                    Err(broadcast::error::RecvError::Closed) => self.resync().await?,
                },
            },
        };
        self.done = matches!(update, Update::Finished { .. });
        Some(update)
    }

    async fn resync(&mut self) -> Option<Update> {
        let fresh = self.runtime.follow(self.run).await.ok()?;
        self.updates = fresh.updates;
        self.queued = fresh.queued;
        if let Some(Update::Finished { .. }) = self.queued.last() {
            return self.queued.pop();
        }
        // The draft is sent again in full, so the client must drop what it has.
        Some(Update::DraftDiscarded {
            reason: "reconnected to live output".to_owned(),
        })
    }
}

impl Inner {
    async fn actor(self: Arc<Self>, agent: AgentId, wake: Arc<Notify>) {
        while !self.shutdown.is_cancelled() {
            let next = self.store.call(move |db| db.next_run(agent)).await;
            let outcome = match next {
                Ok(Some(run)) => self.admit_and_execute(run).await,
                Ok(None) => {
                    tokio::select! {
                        () = self.shutdown.cancelled() => return,
                        () = wake.notified() => continue,
                    }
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

    async fn admit_and_execute(&self, run: RunId) -> Result<(), StorageError> {
        let cancel = self.hub.token(run);
        let mut waited = false;
        let blocked = |reason: &str| {
            waited = true;
            let reason = Some(reason.to_owned());
            self.hub.publish(run, Update::Waiting { reason });
        };
        let _admission = tokio::select! {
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
        self.execute(run).await
    }

    async fn execute(&self, run: RunId) -> Result<(), StorageError> {
        // Taken before ownership, so a cancel can never slip between the two.
        let cancel = self.hub.token(run);
        if let Some(execution) = self.store.call(move |db| db.start(run)).await? {
            let failure = tokio::select! {
                biased;
                // The canceller has recorded the outcome; on shutdown the run stays resumable.
                () = cancel.cancelled() => {
                    self.hub.forget(run);
                    return Ok(());
                }
                result = time::timeout(RUN_DEADLINE, self.drive(&execution)) => match result {
                    Ok(Ok(())) | Ok(Err(RunError::Storage(StorageError::Superseded))) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("stopped: the task exceeded its time limit".to_owned()),
                },
            };
            if let Some(reason) = failure {
                self.store.call(move |db| db.fail(run, &reason)).await?;
            }
        }
        let view = self.store.call(move |db| db.run(run)).await?;
        if crate::storage::is_terminal(view.status) {
            self.hub.finish(view);
        }
        Ok(())
    }

    async fn drive(&self, execution: &Execution) -> Result<(), RunError> {
        let model = &execution.config.model;
        let key = key_for(model).await.map_err(RunError::Failed)?;
        let (provider, use_tools, endpoint) = match model {
            ModelSettings::Mock { script } => {
                let mock = load_mock(script).map_err(RunError::Failed)?;
                (Provider::Mock(mock), true, "mock".to_owned())
            }
            ModelSettings::OpenaiCompatible {
                name,
                endpoint,
                tools,
                streaming,
                server,
                keep_alive_secs,
                ..
            } => {
                let provider = if *server == ServerKind::Anthropic {
                    Provider::Anthropic(AnthropicModel {
                        client: self.client.clone(),
                        endpoint: endpoint.clone(),
                        name: name.as_str().to_owned(),
                        key: key.clone(),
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
                let url = endpoint.url().to_string();
                (provider, *tools, url)
            }
        };
        let model_slots = Arc::clone(
            lock(&self.model_slots)
                .entry(endpoint)
                .or_insert_with(|| Arc::new(Semaphore::new(model.concurrency() as usize))),
        );
        let harness = Harness {
            store: self.store.clone(),
            hub: Arc::clone(&self.hub),
            provider,
            key,
            sandbox: Sandbox::new(execution.config.root.clone(), self.data_dir.clone()),
            model_slots,
            use_tools,
            governor: Arc::clone(&self.governor),
            local_model: matches!(model, ModelSettings::OpenaiCompatible { .. })
                && model.is_local(),
        };
        harness.drive(execution).await
    }
}

async fn key_for(model: &ModelSettings) -> Result<Option<Secret>, String> {
    match model {
        ModelSettings::Mock { .. } => Ok(None),
        ModelSettings::OpenaiCompatible {
            endpoint,
            api_key_env,
            stored_key,
            ..
        } => key(endpoint, api_key_env.as_ref(), *stored_key).await,
    }
}

/// The credential for `endpoint`, from the keyring or the named variable. Never a fallback.
async fn key(
    endpoint: &Endpoint,
    variable: Option<&EnvVarName>,
    stored: bool,
) -> Result<Option<Secret>, String> {
    if stored {
        return credential::lookup(credential::PROGRAM, endpoint)
            .await
            .map_err(|error| error.to_string())?
            .map(Some)
            .ok_or_else(|| {
                format!(
                    "no key is stored for {}; open /model and enter it",
                    endpoint.url()
                )
            });
    }
    variable
        .map(|variable| {
            resolve_secret(variable, |name| std::env::var_os(name)).map_err(|error| {
                format!("{error} in the daemon's environment; restart rend with it")
            })
        })
        .transpose()
}

fn load_mock(script: &Path) -> Result<MockModel, String> {
    let text = fs::read_to_string(script)
        .map_err(|error| format!("cannot read mock script {}: {error}", script.display()))?;
    MockModel::from_json(&text).map_err(|error| error.to_string())
}

/// Validates setup input and returns the canonical workspace root.
fn check_setup(root: &Path, model: &ModelSettings) -> Result<PathBuf, String> {
    model.validate()?;
    if let ModelSettings::Mock { script } = model {
        if !script.is_absolute() {
            return Err("the mock script path must be absolute".to_owned());
        }
        load_mock(script)?;
    }
    let root = fs::canonicalize(root)
        .map_err(|error| format!("cannot use {}: {error}", root.display()))?;
    if !root.is_dir() || root.parent().is_none() {
        return Err("the workspace must be a directory other than /".to_owned());
    }
    Ok(root)
}
