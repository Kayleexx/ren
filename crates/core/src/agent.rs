//! The request service the daemon exposes. Execution itself belongs to the scheduler.

use crate::{
    config::resolve_secret,
    credential,
    live::Hub,
    model::{MockModel, catalog, local, remote},
    resource::{self, Governor, Sample},
    scheduler::Registry,
    secret::Secret,
    storage::{Database, StorageError, Store},
};
use protocol::{
    Endpoint, EnvVarName, ErrorBody, ErrorKind, ModelSettings, Request, RequestId, Response, RunId,
    RunView, Update, state::RunState,
};
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use tokio::sync::{Semaphore, broadcast, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const DISK_LOW: &str = "less than 100 MiB free where Ren keeps its data; free space and retry";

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
pub(crate) struct Inner {
    pub(crate) store: Store,
    pub(crate) hub: Arc<Hub>,
    pub(crate) actors: Registry,
    pub(crate) tasks: TaskTracker,
    pub(crate) shutdown: CancellationToken,
    pub(crate) governor: Arc<Governor>,
    pub(crate) model_slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    pub(crate) client: reqwest::Client,
    pub(crate) data_dir: PathBuf,
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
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
        Self::start_sampled(store, data_dir, resource::sample).await
    }

    /// `start` with the machine described by `probe`, for simulating resource pressure.
    pub async fn start_sampled(
        store: Store,
        data_dir: PathBuf,
        probe: impl Fn() -> Sample + Send + Sync + 'static,
    ) -> Result<Self, StartError> {
        let shutdown = CancellationToken::new();
        let runtime = Self {
            inner: Arc::new(Inner {
                store,
                hub: Arc::new(Hub::new(shutdown.clone())),
                actors: Registry::default(),
                tasks: TaskTracker::new(),
                shutdown,
                governor: Arc::new(Governor::new(probe)),
                model_slots: Mutex::default(),
                client: local::client()?,
                data_dir,
            }),
        };
        for agent in runtime.inner.store.call(Database::recover).await? {
            runtime.inner.wake(agent);
        }
        runtime
            .inner
            .tasks
            .spawn(Arc::clone(&runtime.inner).learner());
        Ok(runtime)
    }

    /// Stops executing. Unfinished runs stay recorded and resume on the next start.
    pub async fn shutdown(&self) {
        self.inner.shutdown.cancel();
        self.inner.tasks.close();
        self.inner.tasks.wait().await;
        if let Err(error) = self.inner.store.call(Database::release_claims).await {
            tracing::warn!(%error, "could not hand back claims; they will be recovered");
        }
    }

    /// Agents that currently have an actor in memory.
    pub fn loaded_agents(&self) -> usize {
        self.inner.actors.len()
    }

    async fn settle(&self) -> Result<(), ErrorBody> {
        self.inner.settle().await.map_err(storage_error)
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
                    return Err(refuse(ErrorKind::Storage, DISK_LOW));
                }
                let (run, agent) = store
                    .call(move |db| db.submit(workspace, &agent, &text, request_id))
                    .await
                    .map_err(storage_error)?;
                self.inner.wake(agent);
                Response::Accepted(run)
            }
            Request::Cancel { run } => {
                let view = store
                    .call(move |db| db.cancel(run))
                    .await
                    .map_err(storage_error)?;
                self.settle().await?;
                self.inner.hub.finish(view.clone());
                Response::Run(view)
            }
            Request::ListRuns { workspace, limit } => {
                let mut runs = store
                    .call(move |db| db.list_runs(workspace, limit))
                    .await
                    .map_err(storage_error)?;
                runs.iter_mut().for_each(|run| self.explain_wait(run));
                Response::Runs(runs)
            }
            Request::Activity { workspace, after } => Response::Activity(
                store
                    .call(move |db| db.activity(workspace, after))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Inspect { run } => {
                let mut report = store
                    .call(move |db| db.inspect_run(run))
                    .await
                    .map_err(storage_error)?;
                self.explain_wait(&mut report.run);
                Response::Report(Box::new(report))
            }
            Request::Context { run, call } => Response::Context(Box::new(
                store
                    .call(move |db| db.context(run, call))
                    .await
                    .map_err(storage_error)?,
            )),
            Request::Decide {
                operation,
                decision,
            } => {
                let run = store
                    .call(move |db| db.decide(operation, decision))
                    .await
                    .map_err(storage_error)?;
                self.settle().await?;
                Response::Accepted(run)
            }
            Request::Permissions { workspace, agent } => Response::Permissions(
                store
                    .call(move |db| db.permissions(workspace, &agent))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::SetPermission {
                workspace,
                agent,
                tool,
                permission,
            } => {
                store
                    .call(move |db| {
                        // Only the runs that used the old rule are looked at.
                        for run in db.set_permission(workspace, &agent, &tool, permission)? {
                            db.enforce(run)?;
                        }
                        Ok(())
                    })
                    .await
                    .map_err(storage_error)?;
                self.settle().await?;
                Response::Done
            }
            Request::Conversation { workspace, agent } => Response::Conversation(
                store
                    .call(move |db| db.conversation(workspace, &agent))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Memories {
                workspace,
                query,
                history,
                limit,
            } => Response::Memories(
                store
                    .call(move |db| db.memories(workspace, query.as_deref(), history, limit))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Memory { workspace, memory } => Response::MemoryDetail(Box::new(
                store
                    .call(move |db| db.memory(workspace, memory))
                    .await
                    .map_err(storage_error)?,
            )),
            Request::MemoryTimeline { workspace, limit } => Response::Timeline(
                store
                    .call(move |db| db.memory_timeline(workspace, limit))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Remember { workspace, draft } => {
                if resource::disk_is_low(&self.inner.data_dir) {
                    return Err(refuse(ErrorKind::Storage, DISK_LOW));
                }
                let view = store
                    .call(move |db| db.remember(workspace, &draft, request_id))
                    .await
                    .map_err(storage_error)?;
                Response::Memories(vec![view])
            }
            Request::Revise {
                workspace,
                memory,
                expected,
                edit,
            } => {
                let view = store
                    .call(move |db| db.revise(workspace, memory, expected, &edit))
                    .await
                    .map_err(storage_error)?;
                Response::Memories(vec![view])
            }
            Request::Forget {
                workspace,
                memory,
                expected,
            } => {
                let derived = store
                    .call(move |db| db.forget(workspace, memory, expected))
                    .await
                    .map_err(storage_error)?;
                // Runs that held the note have ended; stop them.
                self.settle().await?;
                Response::Forgotten(derived)
            }
            Request::Review {
                workspace,
                memory,
                accept,
            } => {
                store
                    .call(move |db| db.review(workspace, memory, accept))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
            Request::Learning { workspace, set } => Response::Learning(
                store
                    .call(move |db| {
                        if let Some(on) = set {
                            db.set_learning(workspace, on)?;
                        }
                        db.learning(workspace)
                    })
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

    /// Adds the live reason a run has not started, which storage does not keep.
    fn explain_wait(&self, run: &mut RunView) {
        if run.waiting.is_none() && matches!(run.status, RunState::Queued | RunState::Running) {
            run.waiting = self.inner.hub.waiting(run.id);
        }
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
            .call(move |db| Ok((db.run(run)?, db.needs_user(run)?)))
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
            Ok((view, _)) if crate::storage::is_terminal(view.status) => {
                self.inner.hub.forget(run);
                follow.queued.push(Update::Finished { run: view });
            }
            Ok((_, true)) => follow.queued.push(Update::Blocked {
                reason: "waiting for your answer".to_owned(),
            }),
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

pub(crate) async fn key_for(model: &ModelSettings) -> Result<Option<Secret>, String> {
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

pub(crate) fn load_mock(script: &Path) -> Result<MockModel, String> {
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
