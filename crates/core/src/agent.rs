//! The request service the daemon exposes. Execution itself belongs to the scheduler.

mod drafts;
mod inner;
mod receipt;
mod service;

pub use service::{Bypassing, Follow};
use std::time::Duration;

use crate::{
    chatgpt::ChatGpt,
    clock::{Clock, SystemClock},
    config::resolve_secret,
    credential,
    gate::ServerGates,
    harness::{Bypass, Held},
    live::Hub,
    model::{MockModel, catalog, clear_app_folders, list_app, local, remote},
    resource::{self, Governor, Sample},
    scheduler::Registry,
    secret::Secret,
    storage::Kept,
    storage::{Database, StorageError, Store, moved},
    tool::{MAX_REFERENCES, MISSING, Sandbox, Tool, references, temporary},
};
use protocol::{
    AgentId, AgentName, AttachmentView, Endpoint, EnvVarName, ErrorBody, ErrorKind, EventKind,
    KeptView, LeftView, ModelSettings, ModelSpend, OwnModel, Permission, Request, RequestId,
    Response, RunId, RunView, SearchScope, SearchView, ServerKind, SessionId, UndoView, Update,
    WorkspaceId, state::RunState,
};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};
use tokio::sync::{broadcast, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

const DISK_LOW: &str = "less than 100 MiB free where Ren keeps its data; free space and retry";
const MAX_ATTACHED_BYTES: u64 = 32 * 1024;
const NOT_A_FILE: &str = "no such file, so it is sent as ordinary words";

#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("cannot create the HTTP client: {0}")]
    Http(#[from] reqwest::Error),
    #[error("cannot set up the ChatGPT sign-in: {0}")]
    Plan(&'static str),
}

const SILENCE: Duration = Duration::from_secs(2 * 60);
const PATIENCE: Duration = Duration::from_secs(60 * 60);
const STUCK_AFTER: Duration = Duration::from_secs(10 * 60);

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
    pub(crate) gates: ServerGates,
    pub(crate) client: reqwest::Client,
    pub(crate) data_dir: PathBuf,
    pub(crate) learning_asked: tokio::sync::Notify,
    pub(crate) unwatched: Mutex<HashSet<RunId>>,
    pub(crate) web: Arc<crate::web::Web>,
    pub(crate) silence: AtomicU64,
    pub(crate) stuck_after: AtomicU64,
    pub(crate) patience: AtomicU64,
    pub(crate) plan: Arc<ChatGpt>,
    pub(crate) bypass: Arc<Bypass>,
    pub(crate) undoing: tokio::sync::Mutex<()>,
    pub(crate) seen: Mutex<HashMap<String, drafts::Seen>>,
    pub(crate) backing_up: tokio::sync::Mutex<()>,
    pub(crate) erasing: Arc<AtomicUsize>,
    pub(crate) pricing: Mutex<HashMap<String, tokio::time::Instant>>,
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
    pub fn stuck_work_restarts_after(&self, stuck: Duration) {
        let stuck = stuck.as_millis() as u64;
        self.inner.stuck_after.store(stuck, Ordering::Relaxed);
    }

    pub fn gives_up_on_busy_models_after(&self, patience: Duration) {
        let patience = u64::try_from(patience.as_millis()).unwrap_or(u64::MAX);
        self.inner.patience.store(patience, Ordering::Relaxed);
    }

    pub fn fail_silent_models_after(&self, silence: Duration) {
        let silence = silence.as_millis() as u64;
        self.inner.silence.store(silence, Ordering::Relaxed);
    }

    pub fn recheck_pages_every(&self, every: Duration) {
        self.inner.web.check_every(every);
    }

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
        let client = local::client()?;
        clear_app_folders(&data_dir);
        crate::check::clear(&data_dir);
        let plan = Arc::new(ChatGpt::new(client.clone()).map_err(StartError::Plan)?);
        let runtime = Self {
            inner: Arc::new(Inner {
                store,
                hub: Arc::new(Hub::new(shutdown.clone())),
                actors: Registry::default(),
                tasks: TaskTracker::new(),
                shutdown,
                governor: Arc::new(Governor::new(probe)),
                gates: ServerGates::default(),
                client,
                plan,
                data_dir,
                learning_asked: tokio::sync::Notify::new(),
                unwatched: Mutex::default(),
                web: Arc::default(),
                silence: AtomicU64::new(SILENCE.as_millis() as u64),
                stuck_after: AtomicU64::new(STUCK_AFTER.as_millis() as u64),
                patience: AtomicU64::new(PATIENCE.as_millis() as u64),
                bypass: Arc::default(),
                undoing: tokio::sync::Mutex::default(),
                seen: Mutex::default(),
                backing_up: tokio::sync::Mutex::default(),
                erasing: Arc::default(),
                pricing: Mutex::default(),
            }),
        };
        runtime.inner.reconcile_edits().await?;
        runtime.reconcile_drafts().await?;
        for agent in runtime.inner.store.call(Database::recover).await? {
            runtime.inner.wake(agent);
        }
        runtime
            .inner
            .tasks
            .spawn(Arc::clone(&runtime.inner).learner());
        runtime
            .inner
            .tasks
            .spawn(Arc::clone(&runtime.inner).watcher());
        runtime
            .inner
            .tasks
            .spawn(Arc::clone(&runtime.inner).reply_saver());
        runtime
            .inner
            .tasks
            .spawn(Arc::clone(&runtime.inner).keep_backups());
        Ok(runtime)
    }

    /// Stops executing. Unfinished runs stay recorded and resume on the next start.
    pub async fn shutdown(&self) {
        self.inner.hub.save(&self.inner.store).await;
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

    pub async fn unfinished(&self) -> Result<u32, ErrorBody> {
        self.inner
            .store
            .call(|db| db.unfinished_runs())
            .await
            .map_err(storage_error)
    }

    /// Handles every request except `Status` and `Follow`, which belong to the connection.
    pub async fn handle(
        &self,
        request_id: RequestId,
        request: Request,
    ) -> Result<Response, ErrorBody> {
        let store = &self.inner.store;
        let response = match request {
            Request::Status
            | Request::Follow { .. }
            | Request::Pull { .. }
            | Request::SignIn
            | Request::Bypass { .. } => {
                return Err(refuse(ErrorKind::Protocol, "not a service request"));
            }
            // The connection that asked stops the process once it has replied.
            Request::Shutdown => Response::Stopping(self.unfinished().await?),
            Request::Watch { after } => {
                let mut changes = store.changes();
                tokio::select! {
                    () = self.inner.shutdown.cancelled() => {
                        return Err(refuse(ErrorKind::ShuttingDown, "Ren is stopping"));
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
            Request::Models { provider, .. } if provider.server.app().is_some() => {
                Response::Models(
                    list_app(provider.server, &self.inner.data_dir)
                        .await
                        .map_err(|e| refuse(ErrorKind::ModelUnavailable, e.to_string()))?,
                )
            }
            Request::Models { provider, refresh } => Response::Models(
                self.list_models(&provider, refresh)
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?,
            ),
            Request::Probe { model } => {
                model
                    .validate()
                    .map_err(|e| refuse(ErrorKind::InvalidInput, e))?;
                let key = match &model {
                    ModelSettings::OpenaiCompatible { endpoint, .. } if model.uses_plan() => {
                        self.plan_token(endpoint).await
                    }
                    _ => key_for(&model).await,
                }
                .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?;
                let report = local::verify(&self.inner.client, &model, key, &self.inner.data_dir)
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?;
                Response::Probed(report)
            }
            Request::Plan => Response::Plan(
                self.inner
                    .plan
                    .status()
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?,
            ),
            Request::SignOut => Response::SignedOut {
                confirmed: self
                    .inner
                    .plan
                    .sign_out()
                    .await
                    .map_err(|e| refuse(ErrorKind::ModelUnavailable, e))?,
            },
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
                Response::Workspace(Box::new(self.with_price(view)))
            }
            Request::Resolve { directory } => Response::Workspace(Box::new(
                self.with_price(
                    store
                        .call(move |db| db.resolve(&directory))
                        .await
                        .map_err(storage_error)?,
                ),
            )),
            Request::DefaultWorkspace => Response::Workspace(Box::new(
                self.with_price(
                    store
                        .call(|db| db.default_workspace())
                        .await
                        .map_err(storage_error)?,
                ),
            )),
            Request::CreateAgent {
                workspace,
                name,
                purpose,
                avatar,
            } => Response::Agent(Box::new(
                store
                    .call(move |db| {
                        db.create_agent_as(workspace, &name, &purpose, avatar, request_id)
                    })
                    .await
                    .map_err(storage_error)?,
            )),
            Request::AgentModel {
                workspace,
                name,
                model,
            } => {
                if let Some(OwnModel {
                    settings: ModelSettings::Mock { script },
                    ..
                }) = &model
                {
                    load_mock(script).map_err(|e| refuse(ErrorKind::InvalidInput, e))?;
                }
                Response::Agent(Box::new(
                    store
                        .call(move |db| db.set_agent_model(workspace, &name, model.as_ref()))
                        .await
                        .map_err(storage_error)?,
                ))
            }
            Request::EditAgent {
                workspace,
                name,
                purpose,
                expected,
                avatar,
            } => Response::Agent(Box::new(
                store
                    .call(move |db| {
                        db.edit_agent(workspace, &name, purpose.as_ref(), expected, avatar)
                    })
                    .await
                    .map_err(storage_error)?,
            )),
            Request::ListAgents { workspace } => {
                let mut agents = store
                    .call(move |db| db.list_agents(workspace))
                    .await
                    .map_err(storage_error)?;
                let bypassed = self.inner.bypass.agents();
                for agent in &mut agents {
                    agent.bypassed = bypassed.contains(&agent.id);
                    if let Some(own) = &agent.model {
                        agent.price = self.price(&own.settings);
                    }
                }
                Response::Agents(agents)
            }
            Request::Submit {
                workspace,
                agent,
                text,
                objective,
                now,
            } => {
                if resource::disk_is_low(&self.inner.data_dir) {
                    return Err(refuse(ErrorKind::Storage, DISK_LOW));
                }
                if now && objective.is_some() {
                    let reason = "a goal runs over many steps; it cannot go ahead of other work";
                    return Err(refuse(ErrorKind::InvalidInput, reason));
                }
                self.check_attachments(workspace, agent.clone(), text.as_str())
                    .await?;
                let goal = objective.is_some();
                let (run, agent, models) = store
                    .call(move |db| {
                        let (run, agent) = db.submit_with(
                            workspace,
                            &agent,
                            &text,
                            request_id,
                            objective.as_ref(),
                            None,
                        )?;
                        if now {
                            db.hurry(run)?;
                        }
                        let models = goal.then(|| db.models_of(run));
                        Ok((run, agent, models))
                    })
                    .await
                    .map_err(storage_error)?;
                if let Some(models) = models.and_then(Result::ok) {
                    self.priced(models);
                }
                self.inner.asked(agent);
                Response::Accepted(run)
            }
            Request::Continue { run } => {
                if resource::disk_is_low(&self.inner.data_dir) {
                    return Err(refuse(ErrorKind::Storage, DISK_LOW));
                }
                let (run, agent) = store
                    .call(move |db| db.continue_run(run, request_id))
                    .await
                    .map_err(storage_error)?;
                self.inner.asked(agent);
                Response::Accepted(run)
            }
            Request::Objective { run, action } => {
                let (mut view, models) = store
                    .call(move |db| Ok((db.change_objective(run, &action)?, db.models_of(run)?)))
                    .await
                    .map_err(storage_error)?;
                view.models = self.priced(models);
                self.settle().await?;
                Response::Objective(Box::new(view))
            }
            Request::Delegate {
                workspace,
                agent,
                helper,
                text,
            } => {
                if resource::disk_is_low(&self.inner.data_dir) {
                    return Err(refuse(ErrorKind::Storage, DISK_LOW));
                }
                self.check_attachments(workspace, helper.clone(), text.as_str())
                    .await?;
                let (run, helper) = store
                    .call(move |db| db.ask_helper(workspace, &agent, &helper, &text, request_id))
                    .await
                    .map_err(storage_error)?;
                self.inner.asked(helper);
                Response::Accepted(run)
            }
            Request::Sessions {
                workspace,
                query,
                archived,
            } => Response::Sessions(
                store
                    .call(move |db| db.sessions(workspace, query.as_deref(), archived))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::ChangeSession {
                workspace,
                session,
                change,
            } => {
                store
                    .call(move |db| db.change_session(workspace, session, &change))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
            Request::Search {
                workspace,
                query,
                scope,
            } => Response::Found(Box::new(self.search(workspace, query, scope).await?)),
            Request::Attachments {
                workspace,
                agent,
                text,
            } => Response::Attachments(self.attachments(workspace, agent, &text).await?),
            Request::Cancel { run } => {
                let view = store
                    .call(move |db| db.cancel(run))
                    .await
                    .map_err(storage_error)?;
                self.settle().await?;
                self.inner.hub.finish(view.clone());
                Response::Run(Box::new(view))
            }
            Request::Keep { run, on } => {
                let view = store
                    .call(move |db| {
                        db.set_kept(run, on)?;
                        db.run(run)
                    })
                    .await
                    .map_err(storage_error)?;
                Response::Run(Box::new(view))
            }
            Request::Diff { operation } => Response::Diff(Box::new(
                store
                    .call(move |db| db.diff(operation))
                    .await
                    .map_err(storage_error)?,
            )),
            Request::Draft { run } => Response::Draft(Box::new(self.draft_view(run).await?)),
            Request::Apply {
                run,
                keep_mine,
                partial,
            } => Response::Undone(self.apply(run, keep_mine, partial).await?),
            Request::Discard { run } => Response::Draft(Box::new(self.discard(run).await?)),
            Request::Undo { run } => Response::Undone(match self.unapply(run, false).await? {
                Some(view) => view,
                None => self.undo(run).await?,
            }),
            Request::UndoPreview { run } => {
                Response::Undone(match self.unapply(run, true).await? {
                    Some(view) => view,
                    None => self.undo_preview(run).await?,
                })
            }
            Request::DeleteTask { run } => Response::Forgotten(
                self.inner
                    .erase(move |db| db.delete_task(run))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::Auto { run, on } => {
                store
                    .call(move |db| db.set_auto(run, on))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
            Request::SetTestCommand { workspace, command } => {
                store
                    .call(move |db| db.set_test_command(workspace, command.as_deref()))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
            Request::SetWebSearch { service } => {
                if let Some(service) = &service {
                    let key = std::env::var("TAVILY_API_KEY").ok().map(Secret::new);
                    crate::web::Search::parse(service, key)
                        .map_err(|why| refuse(ErrorKind::InvalidInput, why))?;
                }
                store
                    .call(move |db| db.set_web_search_service(service.as_deref()))
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
            Request::Check { workspace, run } => {
                Response::Kept(self.inner.check(workspace, run, Duration::ZERO).await?)
            }
            Request::Hurry { run } => {
                let (view, agent) = store
                    .call(move |db| {
                        let agent = db.hurry_queued(run)?;
                        Ok((db.run(run)?, agent))
                    })
                    .await
                    .map_err(storage_error)?;
                self.inner.asked(agent);
                Response::Run(Box::new(view))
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
                let report = store
                    .call(move |db| {
                        let mut report = db.inspect_run(run)?;
                        if db.has_parts(run)? {
                            report.objective = db.objective(run)?.filter(|o| o.run == run);
                        }
                        let models = match report.objective {
                            Some(_) => db.models_of(run)?,
                            None => Vec::new(),
                        };
                        Ok((report, models))
                    })
                    .await
                    .map_err(storage_error)?;
                let (mut report, models) = report;
                if let Some(objective) = report.objective.as_mut() {
                    objective.models = self.priced(models);
                }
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
            } => {
                self.inner.recheck_notes(workspace).await?;
                Response::Memories(
                    store
                        .call(move |db| db.memories(workspace, query.as_deref(), history, limit))
                        .await
                        .map_err(storage_error)?,
                )
            }
            Request::Memory { workspace, memory } => {
                self.inner.recheck_notes(workspace).await?;
                Response::MemoryDetail(Box::new(
                    store
                        .call(move |db| db.memory(workspace, memory))
                        .await
                        .map_err(storage_error)?,
                ))
            }
            Request::Connections {
                workspace,
                agent,
                query,
            } => Response::Connections(Box::new(
                store
                    .call(move |db| db.connections(workspace, &agent, &query))
                    .await
                    .map_err(storage_error)?,
            )),
            Request::Entities {
                workspace,
                agent,
                text,
            } => Response::Entities(
                store
                    .call(move |db| db.entities(workspace, &agent, &text))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::RebuildConnections => {
                store
                    .call(Database::rebuild_connections)
                    .await
                    .map_err(storage_error)?;
                Response::Done
            }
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
                let observation = self.graph_evidence(workspace, &draft.content).await?;
                let view = store
                    .call(move |db| {
                        db.remember_observed(workspace, &draft, request_id, observation.as_ref())
                    })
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
                let observation = if let Some(content) = &edit.content {
                    self.graph_evidence(workspace, content).await?
                } else {
                    None
                };
                let view = store
                    .call(move |db| {
                        db.revise_observed(workspace, memory, expected, &edit, observation.as_ref())
                    })
                    .await
                    .map_err(storage_error)?;
                Response::Memories(vec![view])
            }
            Request::Forget {
                workspace,
                memory,
                expected,
            } => Response::Forgotten(
                self.inner
                    .erase(move |db| db.forget(workspace, memory, expected))
                    .await
                    .map_err(storage_error)?,
            ),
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
            Request::Learning {
                workspace,
                set,
                limit,
            } => {
                let view = store
                    .call(move |db| {
                        if set.is_some() || limit.is_some() {
                            db.set_learning(workspace, set, limit)?;
                        }
                        db.learning(workspace)
                    })
                    .await
                    .map_err(storage_error)?;
                self.inner.learning_asked.notify_one();
                Response::Learning(view)
            }
            Request::Dream {
                workspace,
                deep,
                stop,
            } => {
                let view = store
                    .call(move |db| {
                        db.dream(workspace, deep, stop)?;
                        db.learning(workspace)
                    })
                    .await
                    .map_err(storage_error)?;
                self.inner.learning_asked.notify_one();
                Response::Learning(view)
            }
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
                format!(
                    "{error} where Ren can see it. Quit Ren, run `ren shutdown`, set it in your \
                     terminal, then start `ren` there again"
                )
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
