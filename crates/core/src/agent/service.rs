use super::*;

pub(super) const NAMED_CHARS: usize = 60;
const PRICE_RETRY: Duration = Duration::from_secs(600);

#[derive(Debug)]
pub struct Bypassing {
    pub(super) _held: Held,
    pub(super) runtime: Runtime,
    pub(super) workspace: WorkspaceId,
    pub(super) agent: AgentName,
    pub(super) id: AgentId,
    pub(super) session: SessionId,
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

    pub(super) async fn announce_bypass(&self, agent: AgentId) -> Result<(), ErrorBody> {
        self.inner
            .store
            .call(move |db| db.write(|tx| tx.event(EventKind::PermissionChanged { agent })))
            .await
            .map(drop)
            .map_err(storage_error)
    }

    pub(super) async fn undo(&self, run: RunId) -> Result<UndoView, ErrorBody> {
        let inner = Arc::clone(&self.inner);
        let undoing = tokio::spawn(async move {
            let _one = inner.undoing.lock().await;
            let mut view = UndoView::default();
            for open in inner.store.call(move |db| db.undoable(run)).await? {
                let operation = open.operation;
                let started = inner.store.call(move |db| db.start_undo(operation));
                let Some(permit) = started.await? else {
                    continue;
                };
                let path = open.change.path.clone();
                let sandbox = Sandbox::new(open.root, inner.data_dir.clone());
                let spare = temporary(&operation.to_string());
                let undone = tokio::task::spawn_blocking(move || {
                    sandbox.revert(permit, &open.change, &spare)
                })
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
                        let why = inner.explained(operation, why).await?;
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

    pub(super) async fn undo_preview(&self, run: RunId) -> Result<UndoView, ErrorBody> {
        let _one = self.inner.undoing.lock().await;
        let mut view = UndoView::default();
        let mut paths: Vec<Vec<crate::storage::Open>> = Vec::new();
        let opens = self.inner.store.call(move |db| db.undoable(run));
        for open in opens.await.map_err(storage_error)? {
            let same = paths.iter_mut().find(|held| {
                held.first()
                    .is_some_and(|h| h.change.path == open.change.path)
            });
            match same {
                Some(held) => held.push(open),
                None => paths.push(vec![open]),
            }
        }
        for held in paths {
            let Some(first) = held.first() else {
                continue;
            };
            let (operation, path) = (first.operation, first.change.path.clone());
            let sandbox = Sandbox::new(first.root.clone(), self.inner.data_dir.clone());
            let would = tokio::task::spawn_blocking(move || {
                let changes: Vec<_> = held.iter().map(|open| &open.change).collect();
                sandbox.would_revert(&changes)
            })
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?;
            match would {
                Ok(()) => view.undone.push(path),
                Err(why) => {
                    let why = self.inner.explained(operation, why).await;
                    let why = why.map_err(storage_error)?;
                    view.left.push(LeftView { path, why });
                }
            }
        }
        Ok(view)
    }

    pub(super) async fn graph_evidence(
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

    pub(super) async fn search(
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

    pub(super) async fn check_attachments(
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

    pub(super) async fn attachments(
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

    pub(super) fn with_price(&self, view: protocol::WorkspaceView) -> protocol::WorkspaceView {
        protocol::WorkspaceView {
            price: self.price(&view.model),
            ..view
        }
    }

    pub(super) fn priced(
        &self,
        models: Vec<(protocol::ModelSettings, u64, u64)>,
    ) -> Vec<ModelSpend> {
        models
            .into_iter()
            .map(|(model, tokens, calls)| {
                let price = self.price(&model);
                if price == protocol::Price::Unknown {
                    self.look_up_price(&model);
                }
                ModelSpend {
                    price,
                    hosted: !model.is_local(),
                    model: model.describe(),
                    tokens,
                    calls,
                }
            })
            .collect()
    }

    fn look_up_price(&self, model: &protocol::ModelSettings) {
        let Some((provider, name)) = model.listed_by() else {
            return;
        };
        let now = tokio::time::Instant::now();
        let place = provider.endpoint.url().to_string();
        let mut asked = lock(&self.inner.pricing);
        if asked
            .get(&place)
            .is_some_and(|at| at.elapsed() < PRICE_RETRY)
        {
            return;
        }
        asked.insert(place, now);
        drop(asked);
        let runtime = self.clone();
        self.inner.tasks.spawn(async move {
            let listed = tokio::select! {
                () = runtime.inner.shutdown.cancelled() => return,
                listed = runtime.find_price(&provider, &name) => listed,
            };
            if let Err(error) = listed {
                tracing::info!(%error, "model prices are not known");
            }
        });
    }

    async fn find_price(
        &self,
        provider: &protocol::HostedProvider,
        name: &str,
    ) -> Result<(), String> {
        let known = self.list_models(provider, false).await?;
        if known.models.iter().all(|model| model.id != name) {
            self.list_models(provider, true).await?;
        }
        Ok(())
    }

    pub(super) async fn list_models(
        &self,
        provider: &protocol::HostedProvider,
        refresh: bool,
    ) -> Result<protocol::ModelList, String> {
        let key = if provider.server == ServerKind::Chatgpt {
            self.plan_token(&provider.endpoint).await
        } else {
            key(
                &provider.endpoint,
                provider.api_key_env.as_ref(),
                provider.stored_key,
            )
            .await
        }?;
        remote::list(
            &self.inner.client,
            provider,
            key.as_ref(),
            &self.inner.data_dir,
            refresh,
        )
        .await
        .map_err(|error| error.to_string())
    }

    /// Adds the live reason a run has not started, which storage does not keep.
    pub(super) fn price(&self, model: &protocol::ModelSettings) -> protocol::Price {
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

    pub(super) async fn plan_token(&self, endpoint: &Endpoint) -> Result<Option<Secret>, String> {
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

    pub(super) fn explain_wait(&self, run: &mut RunView) {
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
                follow.queued.push(Update::Finished {
                    run: Box::new(view),
                });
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
