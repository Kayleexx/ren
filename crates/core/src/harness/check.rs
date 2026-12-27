use super::{Harness, RunError};
use crate::{
    check::{self, Extra, Limits, Old, Place, Ran},
    model::ModelResponse,
    storage::{Due, Execution},
    tool::{self, Change},
};
use protocol::{CheckView, InvocationId, ToolStatus, Update};
use std::{path::PathBuf, time::Duration};
use tokio::time::Instant;

const PROBING: Duration = Duration::from_secs(120);

impl Harness<'_> {
    async fn run_check(
        &self,
        execution: &Execution,
        command: &str,
        why: &str,
        overrides: &[(String, Vec<u8>)],
        time: Duration,
    ) -> Ran {
        let status = |reason| {
            self.hub.publish(execution.run, Update::Waiting { reason });
        };
        status(Some(why.to_owned()));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let place = Place {
            project: &execution.config.root,
            data_dir: self.sandbox.data_dir(),
            home: home.as_deref(),
            overrides,
        };
        let limits = Limits {
            time,
            ..Limits::default()
        };
        let mut ran = check::run(command, place, limits).await;
        ran.output = self.clean(&tool::hidden(&ran.output));
        status(None);
        ran
    }

    async fn originals(
        root: PathBuf,
        paths: Vec<String>,
        changes: Vec<Change>,
    ) -> Option<Vec<(String, Vec<u8>)>> {
        tokio::task::spawn_blocking(move || {
            paths
                .into_iter()
                .map(|path| {
                    let mut content = Some(std::fs::read(root.join(&path)).ok()?);
                    for change in changes.iter().rev().filter(|c| c.path == path) {
                        content = change.undone(&content?).ok()?;
                    }
                    Some((path, content.unwrap_or_default()))
                })
                .collect()
        })
        .await
        .ok()
        .flatten()
    }

    async fn probe(
        &self,
        execution: &Execution,
        command: &str,
        sources: &[String],
        took: Duration,
    ) -> Vec<String> {
        let each = (took * 3 + Duration::from_secs(30)).min(Limits::default().time);
        let started = Instant::now();
        let mut unloaded = Vec::new();
        let code = sources
            .iter()
            .filter_map(|path| Some((path, check::breaking(path)?)));
        for (path, breaking) in code.take(check::PROBES) {
            if started.elapsed() > PROBING {
                break;
            }
            let Ok(mut content) = std::fs::read(execution.config.root.join(path)) else {
                continue;
            };
            content.extend_from_slice(breaking.as_bytes());
            let why = "checking that your tests load what changed";
            let broken = [(path.clone(), content)];
            let ran = self.run_check(execution, command, why, &broken, each).await;
            if ran.passed() && !ran.disturbed {
                unloaded.push(path.clone());
            }
        }
        unloaded
    }

    async fn judge(&self, execution: &Execution, due: &Due) -> (Ran, CheckView) {
        let command = &due.command;
        let time = Limits::default().time;
        let started = Instant::now();
        let ran = self
            .run_check(execution, command, "running your tests", &[], time)
            .await;
        let took = started.elapsed();
        let changed = check::classify(&due.edits, command);
        let view = |unrestored: Vec<String>| {
            let mut view = check::verdict(command, due.before.as_ref(), &ran, unrestored);
            view.tests_changed.clone_from(&changed.all);
            view
        };
        if ran.unrun.is_none() && ran.code.is_some() && !ran.passed() {
            let why = "running your tests again to rule out a flaky one";
            let again = self.run_check(execution, command, why, &[], time).await;
            if again.passed() {
                let mut flaky = check::flaky(command);
                flaky.tests_changed.clone_from(&changed.all);
                return (again, flaky);
            }
        }
        if !ran.passed() || ran.disturbed {
            let unrestored = changed.all.clone();
            let view = view(unrestored);
            return (ran, view);
        }
        let mut extra = Extra::default();
        let root = execution.config.root.clone();
        if !changed.restore.is_empty() {
            let restore = changed.restore.clone();
            extra.old = match Self::originals(root.clone(), restore, due.changes.clone()).await {
                Some(old) => {
                    let why = "running your old tests on the new code";
                    let old = self.run_check(execution, command, why, &old, time).await;
                    if old.unrun.is_some() || old.disturbed {
                        Old::Unknown
                    } else if !old.passed() {
                        Old::Failed(old.failed)
                    } else if old.tests == Some(0) {
                        Old::NotNeeded
                    } else {
                        Old::Passed
                    }
                }
                None => Old::Unknown,
            };
        }
        if let Some(framework) = check::framework(command) {
            let walked = tokio::task::spawn_blocking(move || check::canaries(&root, framework));
            let canaries = walked.await.unwrap_or_default();
            if !canaries.is_empty() {
                let why = "checking that a failing test is noticed";
                let run = self
                    .run_check(execution, command, why, &canaries, time)
                    .await;
                extra.caught = check::caught(&run);
            }
        }
        extra.unloaded = self.probe(execution, command, &changed.sources, took).await;
        let mut unrestored = changed.inline.clone();
        if extra.caught.is_none() {
            unrestored.extend(changed.hooked.iter().cloned());
        }
        let view = check::hardened(view(unrestored), &extra);
        (ran, view)
    }

    pub(super) async fn baseline(&self, execution: &Execution) -> Result<(), RunError> {
        let Some(command) = self.read(execution, |db, e| db.baseline_due(e)).await? else {
            return Ok(());
        };
        let why = "running your tests before the first change";
        let time = Limits::default().time;
        let ran = self.run_check(execution, &command, why, &[], time).await;
        self.read(execution, move |db, e| {
            db.record_baseline(e, &command, &ran)
        })
        .await?;
        Ok(())
    }

    pub(super) async fn test(
        &self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
    ) -> Result<bool, RunError> {
        let Some(due) = self.read(execution, |db, e| db.check_due(e)).await? else {
            return Ok(false);
        };
        let (ran, mut view) = self.judge(execution, &due).await;
        match due.tries {
            0 => {}
            1 => view.said.push_str(", after one failure was sent back"),
            n => view
                .said
                .push_str(&format!(", after {n} failures were sent back")),
        }
        let written = due.written;
        if ran.passed() || due.tries >= check::retries(due.before.as_ref(), &view, &ran) {
            self.read(execution, move |db, e| {
                db.record_task_check(e, written, &view, &ran)
            })
            .await?;
            return Ok(false);
        }
        let told = check::feedback(due.before.as_ref(), &view, &ran);
        self.hub.publish(
            execution.run,
            Update::Tool {
                call: format!("test check, sent back: {}", view.said),
                status: ToolStatus::Failed,
            },
        );
        let response = response.clone();
        self.read(execution, move |db, e| {
            db.check_failed(e, invocation, &response, written, &view, &ran, &told)
        })
        .await?;
        Ok(true)
    }
}
