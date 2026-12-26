//! The request service the daemon exposes. Execution itself belongs to the scheduler.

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
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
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
    pub(crate) plan: Arc<ChatGpt>,
    pub(crate) bypass: Arc<Bypass>,
    pub(crate) undoing: tokio::sync::Mutex<()>,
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

impl Inner {
    pub(crate) async fn sandbox(&self, workspace: WorkspaceId) -> Result<Sandbox, ErrorBody> {
        let root = self
            .store
            .call(move |db| db.workspace(workspace))
            .await
            .map_err(storage_error)?
            .root;
        Ok(Sandbox::new(root, self.data_dir.clone()))
    }

    async fn reconcile_edits(&self) -> Result<(), StorageError> {
        for open in self.store.call(|db| db.open_edits()).await? {
            let data_dir = self.data_dir.clone();
            let (open, standing) = tokio::task::spawn_blocking(move || {
                let standing = open.standing(&data_dir);
                (open, standing)
            })
            .await
            .map_err(|_| StorageError::Closed)?;
            match standing {
                Ok(standing) => {
                    self.store
                        .call(move |db| db.reconcile_edit(&open, standing))
                        .await?;
                }
                Err(error) => {
                    tracing::warn!(%error, "an interrupted file change could not be checked");
                }
            }
        }
        Ok(())
    }

    pub(crate) async fn sandbox_for(
        &self,
        sandbox: &Sandbox,
        run: RunId,
    ) -> Result<Sandbox, ErrorBody> {
        let allowed = self
            .store
            .call(move |db| db.allowed_for(run))
            .await
            .map_err(storage_error)?;
        Ok(sandbox.allowing(allowed))
    }

    async fn recheck_notes(&self, workspace: WorkspaceId) -> Result<(), ErrorBody> {
        let sources = self
            .store
            .call(move |db| db.workspace_sources(workspace))
            .await
            .map_err(storage_error)?;
        let sandbox = self.sandbox(workspace).await?;
        if sources.is_empty() || !sandbox.is_present() {
            return Ok(());
        }
        let changed = tokio::task::spawn_blocking(move || moved(&sandbox, &sources))
            .await
            .map_err(|e| refuse(ErrorKind::Storage, e.to_string()))?;
        if changed.is_empty() {
            return Ok(());
        }
        self.store
            .call(move |db| db.set_stale(&changed))
            .await
            .map_err(storage_error)
    }

    pub(crate) async fn check(
        &self,
        workspace: WorkspaceId,
        run: Option<RunId>,
        max_age: Duration,
    ) -> Result<Vec<KeptView>, ErrorBody> {
        let kept = self
            .store
            .call(move |db| db.kept(workspace, run))
            .await
            .map_err(storage_error)?;
        if kept.is_empty() {
            return Ok(Vec::new());
        }
        let sandbox = self.sandbox(workspace).await?;
        if !sandbox.is_present() {
            return Err(refuse(
                ErrorKind::Storage,
                "the project folder cannot be read".to_owned(),
            ));
        }
        let mut boxes = Vec::with_capacity(kept.len());
        for one in &kept {
            boxes.push(if crate::kept::closed(&sandbox, one).is_none() {
                sandbox.clone()
            } else {
                self.sandbox_for(&sandbox, one.run).await?
            });
        }
        let (kept, boxes, seen, mut unread) =
            self.fetch_pages(workspace, kept, boxes, max_age).await?;
        let at = SystemClock.now();
        let unwatched = lock(&self.unwatched).clone();
        let latest = self
            .store
            .call(move |db| db.latest_edits(workspace))
            .await
            .map_err(storage_error)?;
        let views = tokio::task::spawn_blocking(move || {
            let mut seen = seen;
            kept.into_iter()
                .zip(boxes)
                .map(|(kept, sandbox)| {
                    if let Some(place) = crate::kept::closed(&sandbox, &kept) {
                        return crate::kept::unread(kept, place, at);
                    }
                    let mut view = crate::kept::check(&sandbox, kept, &mut seen, &latest, at);
                    view.unwatched = unwatched.contains(&view.run);
                    view
                })
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|e| refuse(ErrorKind::Storage, e.to_string()))?;
        let recorded = views.clone();
        self.store
            .call(move |db| recorded.iter().try_for_each(|view| db.record_check(view)))
            .await
            .map_err(storage_error)?;
        unread.extend(views);
        Ok(unread)
    }

    async fn fetch_pages(
        &self,
        workspace: WorkspaceId,
        kept: Vec<Kept>,
        boxes: Vec<Sandbox>,
        max_age: Duration,
    ) -> Result<(Vec<Kept>, Vec<Sandbox>, crate::kept::Seen, Vec<KeptView>), ErrorBody> {
        let store = &self.store;
        let service = store
            .call(|db| db.web_search_service())
            .await
            .map_err(storage_error)?;
        let search = service.and_then(|service| {
            crate::web::Search::parse(&service, crate::harness::tavily_key()).ok()
        });
        let mut seen = crate::kept::Seen::new();
        let (mut open, mut beside, mut unread) = (Vec::new(), Vec::new(), Vec::new());
        for (one, sandbox) in kept.into_iter().zip(boxes) {
            let mut missing = None;
            if crate::kept::pages(&one).next().is_some() {
                let agent = one.agent.clone();
                let rules = store
                    .call(move |db| db.permissions(workspace, &agent))
                    .await
                    .map_err(storage_error)?;
                let closed = rules.iter().any(|rule| {
                    rule.tool == crate::tool::Tool::WebFetch.name()
                        && rule.permission == Permission::Deny
                });
                for read in crate::kept::pages(&one) {
                    let key = (one.limit, read.tool.clone(), read.arguments.clone());
                    if !closed && seen.contains_key(&key) {
                        continue;
                    }
                    let arguments: serde_json::Value =
                        serde_json::from_str(&read.arguments).unwrap_or_default();
                    let url = arguments["url"].as_str().unwrap_or_default();
                    if closed {
                        missing = Some(url.to_owned());
                        continue;
                    }
                    let from = arguments["from"].as_u64().unwrap_or_default();
                    let from = usize::try_from(from).unwrap_or_default();
                    let now = self.web.again(url, search.as_ref(), from, max_age).await;
                    match now {
                        Some(now) => {
                            let limit = one.limit.min(crate::web::PAGE_SHOWN);
                            seen.insert(key, crate::web::clip(now, limit));
                        }
                        None => missing = Some(url.to_owned()),
                    }
                }
            }
            let Some(missing) = missing else {
                open.push(one);
                beside.push(sandbox);
                continue;
            };
            let run = one.run;
            let stored = store
                .call(move |db| db.verdict(run))
                .await
                .map_err(storage_error)?;
            unread.push(match stored {
                Some(view) => KeptView {
                    unwatched: true,
                    unread: Some(missing),
                    ..view
                },
                None => crate::kept::unread(one, missing, SystemClock.now()),
            });
        }
        Ok((open, beside, seen, unread))
    }
}

#[derive(Debug)]
pub struct Bypassing {
    _held: Held,
    runtime: Runtime,
    workspace: WorkspaceId,
    agent: AgentName,
    id: AgentId,
    session: SessionId,
}

impl Bypassing {
    pub async fn finish(self) -> Result<(), ErrorBody> {
        let Self {
            _held, runtime, id, ..
        } = self;
        drop(_held);
        runtime.announce_bypass(id).await
    }

    pub async fn ended(&self) {
        let inner = &self.runtime.inner;
        let mut changes = inner.store.changes();
        loop {
            let (workspace, agent) = (self.workspace, self.agent.clone());
            let now = inner
                .store
                .call(move |db| db.conversation_of(workspace, &agent))
                .await;
            if now.ok() != Some(self.session) {
                return;
            }
            tokio::select! {
                () = inner.shutdown.cancelled() => return,
                changed = changes.changed() => if changed.is_err() { return },
            }
        }
    }
}

impl Runtime {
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
                bypass: Arc::default(),
                undoing: tokio::sync::Mutex::default(),
            }),
        };
        runtime.inner.reconcile_edits().await?;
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
            Request::Models { provider, .. } if provider.server.app().is_some() => {
                Response::Models(
                    list_app(provider.server, &self.inner.data_dir)
                        .await
                        .map_err(|e| refuse(ErrorKind::ModelUnavailable, e.to_string()))?,
                )
            }
            Request::Models { provider, refresh } => {
                let unavailable = |e: String| refuse(ErrorKind::ModelUnavailable, e);
                let key = if provider.server == ServerKind::Chatgpt {
                    self.plan_token(&provider.endpoint).await
                } else {
                    key(
                        &provider.endpoint,
                        provider.api_key_env.as_ref(),
                        provider.stored_key,
                    )
                    .await
                }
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
                Response::Workspace(view)
            }
            Request::Resolve { directory } => Response::Workspace(
                store
                    .call(move |db| db.resolve(&directory))
                    .await
                    .map_err(storage_error)?,
            ),
            Request::DefaultWorkspace => Response::Workspace(
                store
                    .call(|db| db.default_workspace())
                    .await
                    .map_err(storage_error)?,
            ),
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
                let (run, agent) = store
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
                        Ok((run, agent))
                    })
                    .await
                    .map_err(storage_error)?;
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
                Response::Run(view)
            }
            Request::Keep { run, on } => {
                let view = store
                    .call(move |db| {
                        db.set_kept(run, on)?;
                        db.run(run)
                    })
                    .await
                    .map_err(storage_error)?;
                Response::Run(view)
            }
            Request::Diff { operation } => Response::Diff(Box::new(
                store
                    .call(move |db| db.diff(operation))
                    .await
                    .map_err(storage_error)?,
            )),
            Request::Undo { run } => Response::Undone(self.undo(run).await?),
            Request::Auto { run, on } => {
                store
                    .call(move |db| db.set_auto(run, on))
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
                let report = store
                    .call(move |db| {
                        let mut report = db.inspect_run(run)?;
                        report.objective = db.objective(run)?.filter(|o| o.run == run);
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

    pub async fn bypass(
        &self,
        workspace: WorkspaceId,
        agent: AgentName,
    ) -> Result<Bypassing, ErrorBody> {
        let name = agent.clone();
        let (id, session, denied) = self
            .inner
            .store
            .call(move |db| {
                let rules = db.permissions(workspace, &name)?;
                let denied = rules.iter().any(|rule| {
                    rule.tool == Tool::EditFiles.name() && rule.permission == Permission::Deny
                });
                let id = db.agent(workspace, &name)?.id;
                Ok((id, db.conversation_of(workspace, &name)?, denied))
            })
            .await
            .map_err(storage_error)?;
        if denied {
            let why = format!("@{agent} may not change files; allow that first");
            return Err(refuse(ErrorKind::InvalidInput, why));
        }
        let held = self.inner.bypass.hold(session, id);
        self.announce_bypass(id).await?;
        Ok(Bypassing {
            _held: held,
            runtime: self.clone(),
            workspace,
            agent,
            id,
            session,
        })
    }

    async fn announce_bypass(&self, agent: AgentId) -> Result<(), ErrorBody> {
        self.inner
            .store
            .call(move |db| db.write(|tx| tx.event(EventKind::PermissionChanged { agent })))
            .await
            .map(drop)
            .map_err(storage_error)
    }

    async fn undo(&self, run: RunId) -> Result<UndoView, ErrorBody> {
        let inner = Arc::clone(&self.inner);
        let undoing = tokio::spawn(async move {
            let _one = inner.undoing.lock().await;
            let mut view = UndoView::default();
            for open in inner.store.call(move |db| db.undoable(run)).await? {
                let operation = open.operation;
                if !inner.store.call(move |db| db.start_undo(operation)).await? {
                    continue;
                }
                let path = open.change.path.clone();
                let sandbox = Sandbox::new(open.root, inner.data_dir.clone());
                let spare = temporary(&operation.to_string());
                let undone =
                    tokio::task::spawn_blocking(move || sandbox.revert(&open.change, &spare))
                        .await
                        .map_err(|_| StorageError::Closed)?;
                let done = undone.is_ok();
                inner
                    .store
                    .call(move |db| db.settle_undo(operation, done))
                    .await?;
                let left = view.left.iter().any(|left| left.path == path);
                match undone {
                    Err(why) if !left => {
                        view.undone.retain(|earlier| *earlier != path);
                        view.left.push(LeftView { path, why });
                    }
                    Ok(()) if !left && !view.undone.contains(&path) => view.undone.push(path),
                    _ => {}
                }
            }
            Ok(view)
        });
        undoing
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?
            .map_err(storage_error)
    }

    async fn graph_evidence(
        &self,
        workspace: WorkspaceId,
        content: &str,
    ) -> Result<Option<crate::tool::evidence::Observation>, ErrorBody> {
        let target = crate::tool::evidence::target(content)
            .map_err(|message| refuse(ErrorKind::InvalidInput, message))?;
        let Some(target) = target else {
            return Ok(None);
        };
        let sandbox = self.inner.sandbox(workspace).await?;
        let observing = target.observe(sandbox, &self.inner.governor);
        tokio::time::timeout(crate::tool::evidence::LIMIT, observing)
            .await
            .map_err(|_| refuse(ErrorKind::InvalidInput, "graph evidence read timed out"))?
            .map(Some)
            .map_err(|message| refuse(ErrorKind::InvalidInput, message))
    }

    async fn search(
        &self,
        workspace: WorkspaceId,
        query: String,
        scope: SearchScope,
    ) -> Result<SearchView, ErrorBody> {
        let sandbox = self.inner.sandbox(workspace).await?;
        let contents = scope == SearchScope::Everything;
        let wanted = query.clone();
        let files = tokio::task::spawn_blocking(move || sandbox.find(&wanted, contents))
            .await
            .map_err(|e| refuse(ErrorKind::Storage, e.to_string()))?;
        let mut found = SearchView {
            files,
            ..SearchView::default()
        };
        if contents && !query.trim().is_empty() {
            self.inner
                .store
                .call(move |db| {
                    let query = query.trim();
                    found.sessions = db.sessions(workspace, Some(query), false)?;
                    found.tasks = db.search_runs(workspace, query)?;
                    found.memories = db.memories(workspace, Some(query), false, 20)?;
                    Ok(found)
                })
                .await
                .map_err(storage_error)
        } else {
            Ok(found)
        }
    }

    async fn check_attachments(
        &self,
        workspace: WorkspaceId,
        agent: AgentName,
        text: &str,
    ) -> Result<(), ErrorBody> {
        let refused = self
            .attachments(workspace, agent, text)
            .await?
            .into_iter()
            .find_map(|file| {
                let missing = file.problem.as_deref() == Some(NOT_A_FILE);
                let problem = file.problem.filter(|_| !missing)?;
                Some(format!("cannot attach @{}: {problem}", file.path))
            });
        match refused {
            Some(refused) => Err(refuse(ErrorKind::InvalidInput, refused)),
            None => Ok(()),
        }
    }

    async fn attachments(
        &self,
        workspace: WorkspaceId,
        agent: AgentName,
        text: &str,
    ) -> Result<Vec<AttachmentView>, ErrorBody> {
        let references = references(text);
        if references.is_empty() {
            return Ok(Vec::new());
        }
        let sandbox = self.inner.sandbox(workspace).await?;
        let name = agent.clone();
        let denied = self
            .inner
            .store
            .call(move |db| db.permissions(workspace, &name))
            .await
            .map_err(storage_error)?
            .iter()
            .any(|p| p.tool == "read_file" && p.permission == Permission::Deny);
        tokio::task::spawn_blocking(move || {
            references
                .into_iter()
                .enumerate()
                .map(|(place, reference)| {
                    let measured = if place >= MAX_REFERENCES {
                        Err(format!(
                            "one message can attach at most {MAX_REFERENCES} files"
                        ))
                    } else if denied {
                        Err(format!("@{agent} may not read files"))
                    } else {
                        sandbox.measure(&reference)
                    };
                    let (bytes, lines, mut problem) = match measured {
                        Ok((bytes, lines)) => (bytes, lines, None),
                        Err(problem) => (0, 0, Some(problem)),
                    };
                    if bytes > MAX_ATTACHED_BYTES {
                        problem = Some("too large to attach; add a line range like #1-200".into());
                    }
                    if reference.from.is_none() && problem.as_deref() == Some(MISSING) {
                        problem = Some(NOT_A_FILE.to_owned());
                    }
                    AttachmentView {
                        path: reference.path,
                        from: reference.from,
                        to: reference.to,
                        bytes,
                        lines,
                        problem,
                    }
                })
                .collect()
        })
        .await
        .map_err(|e| refuse(ErrorKind::Storage, e.to_string()))
    }

    fn priced(&self, models: Vec<(protocol::ModelSettings, u64, u64)>) -> Vec<ModelSpend> {
        models
            .into_iter()
            .map(|(model, tokens, calls)| ModelSpend {
                price: self.price(&model),
                hosted: !model.is_local(),
                model: model.describe(),
                tokens,
                calls,
            })
            .collect()
    }

    /// Adds the live reason a run has not started, which storage does not keep.
    fn price(&self, model: &protocol::ModelSettings) -> protocol::Price {
        match model {
            _ if model.uses_plan() => protocol::Price::Plan,
            protocol::ModelSettings::OpenaiCompatible {
                sign_in: Some(protocol::SignIn::Plan),
                ..
            } => protocol::Price::Plan,
            protocol::ModelSettings::OpenaiCompatible { endpoint, name, .. }
                if !model.is_local() =>
            {
                crate::model::remote::price_of(
                    &self.inner.data_dir,
                    endpoint.url().as_ref(),
                    name.as_str(),
                )
            }
            _ => protocol::Price::Free,
        }
    }

    async fn plan_token(&self, endpoint: &Endpoint) -> Result<Option<Secret>, String> {
        if endpoint != self.inner.plan.api() {
            return Err("a ChatGPT sign-in is only sent to OpenAI".to_owned());
        }
        let token = self.inner.plan.token().await;
        token.map(Some).map_err(|error| error.to_string())
    }

    pub fn sign_in(&self) -> mpsc::Receiver<Result<Response, ErrorBody>> {
        let (updates, receiver) = mpsc::channel(2);
        let inner = Arc::clone(&self.inner);
        self.inner.tasks.spawn(async move {
            let show = async |address| {
                let _ = updates.send(Ok(Response::SigningIn { address })).await;
            };
            let outcome = tokio::select! {
                outcome = inner.plan.sign_in(show) => outcome,
                () = updates.closed() => return,
                () = inner.shutdown.cancelled() => return,
            };
            let last = outcome
                .map(Response::Plan)
                .map_err(|e| refuse(ErrorKind::ModelUnavailable, e));
            let _ = updates.send(last).await;
        });
        receiver
    }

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
