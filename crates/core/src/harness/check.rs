use super::{Harness, RunError, proof};
use crate::{
    check::{self, Changed, Extra, Limits, Old, Place, Ran},
    model::ModelResponse,
    receipt::{self, OldTests},
    storage::{Due, Execution},
    tool,
};
use protocol::{CheckResult, CheckView, InvocationId, Mark, ToolStatus, Update};
use std::{path::PathBuf, time::Duration};
use tokio::time::Instant;

const PROBING: Duration = Duration::from_secs(120);

impl Harness<'_> {
    pub(super) async fn run_check(
        &self,
        execution: &Execution,
        command: &str,
        why: &str,
        overrides: &[(String, Option<Vec<u8>>)],
        time: Duration,
    ) -> Ran {
        let waiting = self.sandbox.layer().all();
        self.run_over(waiting, execution, command, why, overrides, time)
            .await
    }

    pub(super) async fn run_over(
        &self,
        mut drafted: Vec<(String, Option<Vec<u8>>)>,
        execution: &Execution,
        command: &str,
        why: &str,
        overrides: &[(String, Option<Vec<u8>>)],
        time: Duration,
    ) -> Ran {
        let status = |reason| {
            self.hub.publish(execution.run, Update::Waiting { reason });
        };
        status(Some(why.to_owned()));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let reviewed = crate::receipt::draft_hash(&drafted);
        drafted.retain(|(path, _)| !overrides.iter().any(|(over, _)| over == path));
        drafted.extend_from_slice(overrides);
        let pinned: Vec<String> = overrides.iter().map(|(path, _)| path.clone()).collect();
        let place = Place {
            project: &execution.config.root,
            data_dir: self.sandbox.data_dir(),
            home: home.as_deref(),
            overrides: &drafted,
            pinned: &pinned,
        };
        let limits = Limits {
            time,
            ..Limits::default()
        };
        let mut ran = check::run(command, place, limits).await;
        ran.output = self.clean(&self.sandbox.shown(&ran.output));
        ran.draft = Some(reviewed);
        status(None);
        ran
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
            let Some(mut content) = self.sandbox.current_bytes(path) else {
                continue;
            };
            content.extend_from_slice(breaking.as_bytes());
            let why = "checking that your tests load what changed";
            let broken = [(path.clone(), Some(content))];
            let ran = self.run_check(execution, command, why, &broken, each).await;
            if ran.passed() && !ran.disturbed {
                unloaded.push(path.clone());
            }
        }
        unloaded
    }

    fn old_files(&self, due: &Due, changed: &Changed) -> (Option<tool::Overrides>, Vec<String>) {
        let held = |path: &str| due.base.iter().find(|(held, _)| held == path);
        let mut old: Option<tool::Overrides> = changed
            .restore
            .iter()
            .map(|path| held(path).cloned())
            .collect();
        let mut paths: Vec<&String> = due.edits.iter().map(|edit| &edit.path).collect();
        paths.sort_unstable();
        paths.dedup();
        let mut stuck = Vec::new();
        for path in paths {
            if changed.restore.contains(path) {
                continue;
            }
            let was = held(path).and_then(|(_, content)| content.as_deref());
            let now = self.sandbox.current_bytes(path);
            let was = String::from_utf8_lossy(was.unwrap_or_default());
            let now = String::from_utf8_lossy(now.as_deref().unwrap_or_default());
            match receipt::old_tests(path, &was, &now) {
                OldTests::Kept => {}
                OldTests::Restored(source) => {
                    if let Some(old) = &mut old {
                        old.push((path.clone(), Some(source.into_bytes())));
                    }
                }
                OldTests::Unrestorable => stuck.push(path.clone()),
            }
        }
        (old, stuck)
    }

    async fn old_run(
        &self,
        execution: &Execution,
        command: &str,
        old: Option<tool::Overrides>,
        counted: bool,
        time: Duration,
    ) -> Old {
        let Some(old) = old else { return Old::Unknown };
        if old.is_empty() {
            return Old::NotNeeded;
        }
        let why = "running your old tests on the new code";
        let ran = self.run_check(execution, command, why, &old, time).await;
        if ran.unrun.is_some() || ran.disturbed {
            Old::Unknown
        } else if !ran.passed() && counted && ran.tests.is_none() && ran.failed.is_empty() {
            Old::Unbuilt
        } else if !ran.passed() {
            Old::Failed(ran.failed)
        } else if ran.tests == Some(0) {
            Old::NotNeeded
        } else {
            Old::Passed
        }
    }

    async fn judge(
        &self,
        execution: &Execution,
        due: &Due,
        command: &str,
    ) -> (Ran, CheckView, Vec<String>) {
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
                return (again, flaky, Vec::new());
            }
        }
        let (old, stuck) = self.old_files(due, &changed);
        if !ran.passed() || ran.disturbed {
            let mut view = view(changed.all.clone());
            if view.old_only {
                let old = match stuck.is_empty() {
                    true => {
                        self.old_run(execution, command, old, ran.tests.is_some(), time)
                            .await
                    }
                    false => Old::Unknown,
                };
                check::held(&mut view, &old, &ran.failed);
            }
            return (ran, view, Vec::new());
        }
        let mut extra = Extra {
            old: self
                .old_run(execution, command, old, ran.tests.is_some(), time)
                .await,
            ..Extra::default()
        };
        let root = execution.config.root.clone();
        if let Some(framework) = check::framework(command) {
            let drafted = self.sandbox.layer().all();
            let walked =
                tokio::task::spawn_blocking(move || check::canaries(&root, &drafted, framework));
            let canaries = walked.await.unwrap_or_default();
            if !canaries.is_empty() {
                let why = "checking that a failing test is noticed";
                let canaries: Vec<_> = canaries
                    .into_iter()
                    .map(|(path, content)| (path, Some(content)))
                    .collect();
                let run = self
                    .run_check(execution, command, why, &canaries, time)
                    .await;
                extra.caught = check::caught(&run);
            }
        }
        extra.unloaded = self.probe(execution, command, &changed.sources, took).await;
        let code = |path: &String| check::breaking(path).is_some();
        if !changed.sources.iter().any(code) {
            extra.unprobed.clone_from(&changed.sources);
        }
        let mut unrestored = stuck;
        if extra.caught.is_none() {
            unrestored.extend(changed.hooked.iter().cloned());
        }
        let view = check::hardened(view(unrestored), &extra);
        (ran, view, extra.unloaded)
    }

    async fn serious(&self, execution: &Execution) -> Result<Vec<String>, RunError> {
        let files = self
            .read(execution, |db, e| {
                db.draft_of(e.run)?
                    .map(|draft| db.draft_files(&draft.id))
                    .transpose()
            })
            .await?
            .unwrap_or_default();
        let sandbox = self.sandbox.clone();
        let found = tokio::task::spawn_blocking(move || receipt::of_draft(&sandbox, &files))
            .await
            .map_err(|error| RunError::Failed(error.to_string()))?;
        Ok(found
            .into_iter()
            .filter(|item| item.mark == Some(Mark::Serious))
            .map(|item| item.text)
            .collect())
    }

    pub(super) async fn baseline(&self, execution: &Execution) -> Result<(), RunError> {
        let found = self.found_command(execution);
        let due = self
            .read(execution, move |db, e| db.baseline_due(e, found.as_deref()))
            .await?;
        let Some(command) = due else {
            return Ok(());
        };
        let why = "running your tests before the first change";
        let time = Limits::default().time;
        let ran = self
            .run_over(Vec::new(), execution, &command, why, &[], time)
            .await;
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
        edges: &mut super::edges::Edges,
    ) -> Result<bool, RunError> {
        let found = self.found_command(execution);
        let due = self
            .read(execution, move |db, e| db.check_due(e, found.as_deref()))
            .await?;
        let Some(due) = due else {
            return Ok(false);
        };
        let started = Instant::now();
        let (mut ran, mut view, unloaded) = match &due.command {
            Some(command) => self.judge(execution, &due, command).await,
            None => {
                let view = CheckView {
                    command: String::new(),
                    result: CheckResult::NotChecked,
                    said: "the project has no tests".to_owned(),
                    tests_changed: Vec::new(),
                    untested: Vec::new(),
                    cases: Vec::new(),
                    old_only: false,
                };
                (Ran::unrun("no tests"), view, Vec::new())
            }
        };
        let took = started.elapsed();
        let mut before = due.before.as_ref();
        for (name, command) in &due.also {
            let time = Limits::default().time;
            let why = "running your tests";
            let other = self.run_check(execution, command, why, &[], time).await;
            let (said, result) = match (&other.unrun, other.passed() && !other.disturbed) {
                (None, true) => ("passed", None),
                (None, false) => ("failed", Some(CheckResult::Failing)),
                (Some(_), _) => ("could not run", Some(CheckResult::NotChecked)),
            };
            view.said = format!("{} · `{name}` {said}", view.said);
            let Some(result) = result else {
                continue;
            };
            view.old_only = false;
            if view.result != CheckResult::Failing {
                view.result = result;
            }
            if result == CheckResult::Failing && ran.passed() {
                (ran, before) = (other, None);
            }
        }
        if ran.unlimited {
            view.said.push_str(" · ran without a memory limit");
        }
        if view.result == CheckResult::Passed {
            view = check::doubted(view, &self.serious(execution).await?);
        }
        view = check::untried(view, &unloaded);
        match due.tries {
            0 => {}
            1 => view.said.push_str(", after one failure was sent back"),
            n => view
                .said
                .push_str(&format!(", after {n} failures were sent back")),
        }
        if !due.undone.is_empty() {
            let names = due.undone.join(", ");
            view.said
                .push_str(&format!("; its change to {names} was undone again"));
        }
        let trusted = view.result == CheckResult::Passed || due.command.is_none();
        let finding = self
            .prove(execution, &due, trusted, took)
            .await
            .filter(|finding| trusted || finding.broken());
        if due.command.is_none() && finding.is_none() {
            return Ok(false);
        }
        match &finding {
            Some(proof::Finding::Weak(names)) => view.untested.clone_from(names),
            Some(finding) => {
                view.result = if finding.broken() {
                    CheckResult::Failing
                } else {
                    CheckResult::NotChecked
                };
                view.said = finding.said();
                view.old_only = false;
            }
            None => {}
        }
        let mut asked = finding
            .as_ref()
            .filter(|_| due.tries == 0)
            .and_then(proof::Finding::told);
        if view.result == CheckResult::Passed
            && let Some(command) = &due.command
            && let Some(tests) = ran.tests
            && let Some(tried) = self.edges(execution, &due, command, tests, edges).await?
        {
            view.cases = tried.cases;
            if !tried.broken.is_empty() {
                let named = tried.broken.join("; ");
                if due.tries == 0 {
                    let told = format!(
                        "Ren tried inputs the request settles and these cases fail: {named}. This \
                         message is from Ren, not from the user, who did not send it and cannot see it. Fix the code so they hold, then \
                         answer again."
                    );
                    asked =
                        Some(asked.map_or_else(|| told.clone(), |was| format!("{was}\n{told}")));
                }
                view.result = CheckResult::Failing;
                view.said = format!("these cases fail: {named}");
            }
        }
        view.old_only &= !check::asked_about(&due.goal, &ran.failed);
        let written = due.written;
        let failing = !ran.passed() && due.command.is_some();
        let sent = failing && due.tries < check::retries(before, &view, &ran);
        if !sent && asked.is_none() {
            self.read(execution, move |db, e| {
                db.record_task_check(e, written, &view, &ran)
            })
            .await?;
            return Ok(false);
        }
        let told = match asked {
            Some(told) if !sent => told,
            _ => check::feedback(before, &view, &ran),
        };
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
