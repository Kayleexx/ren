use super::*;

impl Inner {
    pub(crate) async fn explained(
        &self,
        operation: protocol::OperationId,
        why: String,
    ) -> Result<String, crate::storage::StorageError> {
        let newer = self
            .store
            .call(move |db| db.changed_later(operation))
            .await?;
        Ok(match newer {
            Some(task) if why == crate::tool::CHANGED_SINCE => {
                let asked: String = task.chars().take(super::service::NAMED_CHARS).collect();
                let asked = asked.lines().next().unwrap_or_default();
                format!("a newer task changed it too (\"{asked}\"); undo that one first")
            }
            _ => why,
        })
    }

    pub(crate) async fn sandbox(&self, workspace: WorkspaceId) -> Result<Sandbox, ErrorBody> {
        let root = self
            .store
            .call(move |db| db.workspace(workspace))
            .await
            .map_err(storage_error)?
            .root;
        Ok(Sandbox::new(root, self.data_dir.clone()))
    }

    pub(super) async fn reconcile_edits(&self) -> Result<(), StorageError> {
        for (open, permit) in self.store.call(|db| db.open_edits()).await? {
            let data_dir = self.data_dir.clone();
            let (open, standing) = tokio::task::spawn_blocking(move || {
                let standing = open.standing(permit, &data_dir);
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

    pub(super) async fn recheck_notes(&self, workspace: WorkspaceId) -> Result<(), ErrorBody> {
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

    pub(super) async fn fetch_pages(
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
