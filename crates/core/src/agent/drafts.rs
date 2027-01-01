use super::{receipt::Reviewed, *};
use crate::{
    check::{self, Limits, Place},
    draft::{self, Plan},
    storage::{Draft, DraftStep, Drafted, Why},
};
use protocol::{
    CheckResult, CheckView, DraftState, DraftView, LOOK_AGAIN, LeftView, MixedView, state::RunState,
};
use sha2::{Digest, Sha256};

const NOT_WRITTEN: &str = "Ren has no change of its own in this file";
const STILL_WORKING: &str = "this agent is still working; try again when it finishes";

#[derive(Debug)]
pub(crate) struct Seen {
    steps: Vec<u8>,
    check: Option<(CheckView, check::Ran)>,
}

fn fingerprint(steps: &[DraftStep]) -> Vec<u8> {
    let mut hash = Sha256::new();
    for step in steps {
        for part in [
            Some(step.path.as_bytes()),
            step.was.as_deref(),
            step.put.as_deref(),
        ] {
            hash.update(part.map_or(u64::MAX, |p| p.len() as u64).to_le_bytes());
            hash.update(part.unwrap_or_default());
        }
    }
    hash.finalize().to_vec()
}

impl Runtime {
    async fn drafted(&self, run: RunId) -> Result<Option<(Draft, Vec<Drafted>)>, ErrorBody> {
        self.inner
            .store
            .call(move |db| {
                let Some(draft) = db.draft_of(run)? else {
                    return Ok(None);
                };
                let files = db.draft_files(&draft.id)?;
                Ok(Some((draft, files)))
            })
            .await
            .map_err(storage_error)
    }

    async fn planned(&self, draft: &Draft, files: Vec<Drafted>) -> Result<Plan, ErrorBody> {
        let sandbox = Sandbox::new(draft.root.clone(), self.inner.data_dir.clone());
        tokio::task::spawn_blocking(move || draft::plan(&sandbox, &files))
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))
    }

    async fn open_draft(&self, run: RunId) -> Result<(Draft, Vec<Drafted>), ErrorBody> {
        let (draft, files) = self
            .drafted(run)
            .await?
            .filter(|(draft, _)| draft.state == DraftState::Open)
            .ok_or_else(|| refuse(ErrorKind::InvalidInput, "there is nothing waiting here"))?;
        let id = draft.id.clone();
        let busy = self.inner.store.call(move |db| db.draft_busy(&id)).await;
        if busy.map_err(storage_error)? {
            return Err(refuse(ErrorKind::InvalidInput, STILL_WORKING));
        }
        Ok((draft, files))
    }

    pub(super) async fn draft_view(&self, run: RunId) -> Result<DraftView, ErrorBody> {
        let (draft, files) = self
            .drafted(run)
            .await?
            .ok_or_else(|| refuse(ErrorKind::NotFound, "this task changed no files"))?;
        let root = draft.root.clone();
        let held: Vec<_> = files
            .iter()
            .filter(|file| file.base.is_some() || file.content.is_some())
            .map(|file| (file.path.clone(), file.content.clone()))
            .collect();
        let reviewed = crate::receipt::draft_hash(&held);
        let kept = files.clone();
        let mut plan = self.planned(&draft, files).await?;
        if draft.state != DraftState::Open {
            for file in &mut plan.files {
                let written = kept
                    .iter()
                    .any(|kept| kept.path == file.path && kept.step.as_deref() == Some("done"));
                let applied = draft.state == DraftState::Applied;
                file.merged = false;
                file.conflict = (applied && !written).then(|| NOT_WRITTEN.to_owned());
            }
            plan.steps.clear();
        }
        let (report, halted) = self
            .inner
            .store
            .call(move |db| Ok((db.inspect_run(run)?, db.helper_unfinished(run)?)))
            .await
            .map_err(storage_error)?;
        let mut run_view = report.run;
        let (mut check, mut output) = (run_view.check.take(), report.test_output);
        let stopped = run_view.status != RunState::Completed;
        let unmet = (run_view.unmet || halted) && check.is_none();
        if draft.state == DraftState::Open && (stopped || unmet) {
            let what = if stopped || run_view.unmet {
                "the task"
            } else {
                "a helper"
            };
            check = Some(Box::new(CheckView {
                command: String::new(),
                result: CheckResult::NotChecked,
                said: format!(
                    "{what} did not finish and Ren has not tested it, so look before you apply"
                ),
                tests_changed: Vec::new(),
                untested: Vec::new(),
                cases: Vec::new(),
                old_only: false,
            }));
            output = None;
        }
        if stopped {
            run_view.status = RunState::Failed;
        }
        run_view.unmet |= halted;
        let merged = plan.files.iter().any(|file| file.merged);
        let mut rerun = None;
        if let Some(command) = check.as_ref().map(|check| check.command.clone())
            && !command.is_empty()
            && merged
            && plan.conflicts().is_empty()
        {
            let mut ran = self.rechecked(&command, &root, &plan.steps).await;
            ran.draft = Some(reviewed.clone());
            let (result, said) = match (&ran.unrun, ran.passed()) {
                (Some(why), _) => (
                    CheckResult::NotChecked,
                    format!("`{command}` did not run on the merged result: {why}"),
                ),
                (None, true) => (
                    CheckResult::Passed,
                    format!("`{command}` passed on the merged result"),
                ),
                (None, false) => (
                    CheckResult::Failing,
                    format!("`{command}` fails on the merged result"),
                ),
            };
            let earlier = check
                .take()
                .filter(|earlier| earlier.result != CheckResult::Passed && ran.passed());
            let view = earlier.map_or_else(
                || CheckView {
                    command,
                    result,
                    said,
                    tests_changed: Vec::new(),
                    untested: Vec::new(),
                    cases: Vec::new(),
                    old_only: false,
                },
                |earlier| *earlier,
            );
            output = Some(crate::tool::hidden(&ran.output));
            rerun = Some((view.clone(), ran));
            check = Some(Box::new(view));
        }
        let id = draft.id.clone();
        let partial = self.inner.store.call(move |db| db.partial(&id)).await;
        let partial = draft.state == DraftState::Open && partial.map_err(storage_error)?;
        let continued = self.inner.store.call(move |db| db.continued(run)).await;
        let continued = draft.state == DraftState::Open && continued.map_err(storage_error)?;
        let receipt = self
            .receipt(
                run,
                Reviewed {
                    root: &root,
                    state: draft.state,
                    files: &kept,
                    hash: &reviewed,
                    check: check.as_deref(),
                    rerun: rerun.as_ref().map(|(_, ran)| ran),
                },
            )
            .await?;
        if draft.state == DraftState::Open {
            let seen = Seen {
                steps: fingerprint(&plan.steps),
                check: rerun,
            };
            lock(&self.inner.seen).insert(draft.id.clone(), seen);
        }
        run_view.check.clone_from(&check);
        Ok(DraftView {
            ending: run_view.ending(),
            verdict: run_view.verdict(),
            state: draft.state,
            partial,
            continued,
            task: run_view.input,
            files: plan.files,
            check,
            output,
            receipt: Box::new(receipt),
        })
    }

    async fn rechecked(
        &self,
        command: &str,
        root: &std::path::Path,
        steps: &[DraftStep],
    ) -> check::Ran {
        let overrides: crate::tool::Overrides = steps
            .iter()
            .map(|step| (step.path.clone(), step.put.clone()))
            .collect();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let place = Place {
            project: root,
            data_dir: &self.inner.data_dir,
            home: home.as_deref(),
            overrides: &overrides,
            pinned: &[],
        };
        check::run(command, place, Limits::default()).await
    }

    pub(super) async fn apply(
        &self,
        run: RunId,
        keep_mine: bool,
        partial: bool,
    ) -> Result<UndoView, ErrorBody> {
        let _one = self.inner.undoing.lock().await;
        if let Some((false, view)) = self.finished_first(run).await? {
            return Ok(view);
        }
        let (draft, files) = self.open_draft(run).await?;
        let id = draft.id.clone();
        let unfinished = self.inner.store.call(move |db| db.partial(&id)).await;
        if unfinished.map_err(storage_error)? && !partial {
            return Err(refuse(
                ErrorKind::InvalidInput,
                "this task stopped part way; add --partial to apply unfinished work",
            ));
        }
        let plan = self.planned(&draft, files).await?;
        if !keep_mine && !plan.busy.is_empty() {
            return Ok(UndoView {
                mixed: Vec::new(),
                undone: Vec::new(),
                left: plan.busy,
            });
        }
        let conflicts = plan.conflicts();
        let differs = plan
            .files
            .iter()
            .any(|file| file.merged || file.conflict.is_some());
        let seen = lock(&self.inner.seen).remove(&draft.id);
        if !keep_mine
            && seen
                .as_ref()
                .is_some_and(|seen| seen.steps != fingerprint(&plan.steps))
        {
            let changed = plan
                .files
                .iter()
                .filter(|file| !differs || file.merged || file.conflict.is_some());
            return Ok(UndoView {
                mixed: Vec::new(),
                undone: Vec::new(),
                left: changed
                    .map(|file| LeftView {
                        path: file.path.clone(),
                        why: LOOK_AGAIN.to_owned(),
                    })
                    .collect(),
            });
        }
        if !conflicts.is_empty() && !keep_mine {
            return Ok(UndoView {
                mixed: Vec::new(),
                undone: Vec::new(),
                left: conflicts,
            });
        }
        if plan.blocked && plan.steps.is_empty() {
            return Ok(UndoView {
                mixed: Vec::new(),
                undone: Vec::new(),
                left: conflicts,
            });
        }
        if !conflicts.is_empty() && plan.steps.is_empty() {
            let id = draft.id.clone();
            let dropped = self.inner.store.call(move |db| db.discard_draft(&id)).await;
            dropped.map_err(storage_error)?;
            return Ok(UndoView {
                mixed: Vec::new(),
                undone: Vec::new(),
                left: conflicts,
            });
        }
        if differs {
            self.retested(run, seen.and_then(|seen| seen.check)).await?;
        }
        let mut view = self
            .carried(draft, Why::Asked { partial }, plan.steps)
            .await?;
        view.left.extend(conflicts);
        Ok(view)
    }

    async fn retested(
        &self,
        run: RunId,
        rerun: Option<(CheckView, check::Ran)>,
    ) -> Result<(), ErrorBody> {
        self.inner
            .store
            .call(move |db| {
                let Some(old) = db.inspect_run(run)?.run.check else {
                    return Ok(());
                };
                let (view, ran) = rerun.unwrap_or_else(|| {
                    let view = CheckView {
                        command: old.command.clone(),
                        result: CheckResult::NotChecked,
                        said: "you changed a file after the test ran".to_owned(),
                        tests_changed: Vec::new(),
                        untested: Vec::new(),
                        cases: Vec::new(),
                        old_only: false,
                    };
                    (view, check::Ran::default())
                });
                db.record_applied(run, &view, &ran)
            })
            .await
            .map_err(storage_error)
    }

    async fn carried(
        &self,
        draft: Draft,
        why: Why,
        steps: Vec<DraftStep>,
    ) -> Result<UndoView, ErrorBody> {
        let inner = Arc::clone(&self.inner);
        let carrying = tokio::spawn(async move {
            let id = draft.id.clone();
            let started = inner
                .store
                .call(move |db| db.journal(&id, &steps, why))
                .await?;
            let Some(permit) = started else {
                return Ok(UndoView::default());
            };
            draft::carry(&inner.store, &inner.data_dir, draft, permit).await
        });
        carrying
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?
            .map_err(storage_error)
    }

    async fn finished_first(&self, run: RunId) -> Result<Option<(bool, UndoView)>, ErrorBody> {
        let Some((draft, _)) = self.drafted(run).await? else {
            return Ok(None);
        };
        let unfinished = self.inner.store.call(|db| db.unfinished_drafts()).await;
        let Some((draft, permit)) = unfinished
            .map_err(storage_error)?
            .into_iter()
            .find(|(found, _)| found.id == draft.id)
        else {
            return Ok(None);
        };
        let undoing = draft.undoing;
        let id = draft.id.clone();
        let busy = self.inner.store.call(move |db| db.draft_busy(&id)).await;
        if busy.map_err(storage_error)? {
            return Err(refuse(ErrorKind::InvalidInput, STILL_WORKING));
        }
        let view = draft::carry(&self.inner.store, &self.inner.data_dir, draft, permit)
            .await
            .map_err(storage_error)?;
        Ok(Some((undoing, view)))
    }

    pub(super) async fn discard(&self, run: RunId) -> Result<DraftView, ErrorBody> {
        {
            let _one = self.inner.undoing.lock().await;
            if let Some((false, view)) = self.finished_first(run).await?
                && !view.undone.is_empty()
            {
                return Err(refuse(
                    ErrorKind::InvalidInput,
                    "these changes were already being applied and are now in your files; \
                     undo takes them back",
                ));
            }
            let (draft, _) = self.open_draft(run).await?;
            self.inner
                .store
                .call(move |db| db.discard_draft(&draft.id))
                .await
                .map_err(storage_error)?;
        }
        self.draft_view(run).await
    }

    pub(super) async fn unapply(
        &self,
        run: RunId,
        preview: bool,
    ) -> Result<Option<UndoView>, ErrorBody> {
        let _one = self.inner.undoing.lock().await;
        if !preview && let Some((true, view)) = self.finished_first(run).await? {
            return Ok(Some(view));
        }
        let Some((draft, files)) = self.drafted(run).await? else {
            return Ok(None);
        };
        if preview && draft.undoing {
            let cut = files
                .into_iter()
                .filter(|file| file.step.is_some())
                .map(|file| file.path);
            return Ok(Some(UndoView {
                mixed: Vec::new(),
                undone: cut.collect(),
                left: Vec::new(),
            }));
        }
        match draft.state {
            DraftState::Applied => {}
            DraftState::Open => {
                return Err(refuse(
                    ErrorKind::InvalidInput,
                    "these changes are not in your files yet; discard them instead",
                ));
            }
            DraftState::Undone | DraftState::Discarded => {
                return Err(refuse(
                    ErrorKind::InvalidInput,
                    "this task has no file changes to undo",
                ));
            }
        }
        let mut steps: Vec<DraftStep> = files
            .into_iter()
            .filter(|file| file.step.as_deref() == Some("done"))
            .map(|file| DraftStep {
                path: file.path,
                was: file.put,
                put: file.was,
                mode: file.mode,
            })
            .collect();
        let id = draft.id.clone();
        let mixed = self.mixed(&draft, &steps).await?;
        let shown: Vec<DraftStep> = mixed.iter().map(|(_, step)| step.clone()).collect();
        let shown = fingerprint(&shown);
        if !preview {
            let seen = lock(&self.inner.seen).remove(&id);
            let agreed = seen.is_some_and(|seen| seen.steps == shown);
            let mut before = Vec::new();
            if agreed {
                for (place, step) in &mixed {
                    let asked = std::mem::replace(&mut steps[*place], step.clone());
                    before.push(DraftStep {
                        path: asked.path,
                        was: asked.put,
                        put: asked.was,
                        mode: asked.mode,
                    });
                }
            }
            let mut view = self.carried(draft, Why::Undo, steps).await?;
            for left in &mut view.left {
                if !agreed && mixed.iter().any(|(_, step)| step.path == left.path) {
                    left.why = LOOK_AGAIN.to_owned();
                }
            }
            for step in before {
                if view.left.iter().any(|left| left.path == step.path) {
                    let id = id.clone();
                    let kept = self.inner.store.call(move |db| db.rewrote(&id, &step));
                    kept.await.map_err(storage_error)?;
                }
            }
            self.named(&id, &mut view).await?;
            return Ok(Some(view));
        }
        let sandbox = Sandbox::new(draft.root.clone(), self.inner.data_dir.clone());
        let looked = tokio::task::spawn_blocking(move || {
            let mut view = UndoView::default();
            for (place, step) in steps.into_iter().enumerate() {
                if let Some((_, own)) = mixed.iter().find(|(at, _)| *at == place) {
                    let (diff, ..) = draft::diff(own.was.as_deref(), own.put.as_deref());
                    view.mixed.push(MixedView {
                        path: step.path,
                        diff,
                    });
                    continue;
                }
                match sandbox.disk(&step.path) {
                    Ok(disk) if disk == step.was => view.undone.push(step.path),
                    _ => view.left.push(LeftView {
                        path: step.path,
                        why: crate::tool::CHANGED_SINCE.to_owned(),
                    }),
                }
            }
            view
        });
        let mut view = looked
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?;
        let seen = Seen {
            steps: shown,
            check: None,
        };
        lock(&self.inner.seen).insert(id.clone(), seen);
        self.named(&id, &mut view).await?;
        Ok(Some(view))
    }

    async fn mixed(
        &self,
        draft: &Draft,
        steps: &[DraftStep],
    ) -> Result<Vec<(usize, DraftStep)>, ErrorBody> {
        let mut found = Vec::new();
        for (place, step) in steps.iter().enumerate() {
            let (Some(wrote), Some(before)) = (step.was.clone(), step.put.clone()) else {
                continue;
            };
            let sandbox = Sandbox::new(draft.root.clone(), self.inner.data_dir.clone());
            let path = step.path.clone();
            let looked = tokio::task::spawn_blocking(move || {
                let disk = sandbox.disk(&path).ok().flatten()?;
                let kept = draft::only_its_own(&wrote, &before, &disk)?;
                (disk != wrote).then_some((disk, kept))
            })
            .await
            .map_err(|error| refuse(ErrorKind::Storage, error))?;
            let Some((disk, kept)) = looked else {
                continue;
            };
            let (id, path) = (draft.id.clone(), step.path.clone());
            let later = self.inner.store.call(move |db| db.later_draft(&id, &path));
            if later.await.map_err(storage_error)?.is_none() {
                let own = DraftStep {
                    path: step.path.clone(),
                    was: Some(disk),
                    put: Some(kept),
                    mode: step.mode,
                };
                found.push((place, own));
            }
        }
        Ok(found)
    }

    async fn named(&self, draft: &str, view: &mut UndoView) -> Result<(), ErrorBody> {
        for left in &mut view.left {
            let (id, path) = (draft.to_owned(), left.path.clone());
            let later = self
                .inner
                .store
                .call(move |db| db.later_draft(&id, &path))
                .await
                .map_err(storage_error)?;
            if let Some(task) = later {
                let asked: String = task.chars().take(super::service::NAMED_CHARS).collect();
                let asked = asked.lines().next().unwrap_or_default();
                left.why =
                    format!("a newer task changed it too (\"{asked}\"); undo that one first");
            }
        }
        Ok(())
    }

    pub(super) async fn reconcile_drafts(&self) -> Result<(), StorageError> {
        let unfinished = self.inner.store.call(|db| db.unfinished_drafts()).await?;
        for (draft, permit) in unfinished {
            draft::carry(&self.inner.store, &self.inner.data_dir, draft, permit).await?;
        }
        Ok(())
    }
}
