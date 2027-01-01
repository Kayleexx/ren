use super::Harness;
use crate::{
    check::{self, find, removal},
    storage::{Due, Execution},
};
use std::{collections::BTreeSet, time::Duration};
use tokio::time::Instant;

const REWORKS: [&str; 10] = [
    "refactor",
    "rename",
    "clean up",
    "cleanup",
    "tidy",
    "simplify",
    "restructure",
    "reorganize",
    "extract",
    "reformat",
];
const BROKEN_TEXT: [&str; 4] = [
    "SyntaxError",
    "IndentationError",
    "error: expected",
    "error: unexpected",
];
const STARTING: Duration = Duration::from_secs(5);
const LONGEST: Duration = Duration::from_secs(240);
const NAMED: usize = 3;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Finding {
    NoStart(String),
    Uncovered(Vec<String>),
    PassesWithout,
    NoTest,
    NoTests,
    OutOfTime,
    Weak(Vec<String>),
}

impl Finding {
    pub(super) fn broken(&self) -> bool {
        matches!(self, Self::NoStart(_))
    }

    pub(super) fn said(&self) -> String {
        match self {
            Self::NoStart(line) => format!("the program no longer starts: {line}"),
            Self::Uncovered(names) => format!("no test covers removing {}", listed(names)),
            Self::PassesWithout => "the tests pass without the change too".to_owned(),
            Self::NoTest => "no test was added for this change".to_owned(),
            Self::NoTests => "the project has no tests".to_owned(),
            Self::OutOfTime => "time ran out while checking what was removed".to_owned(),
            Self::Weak(names) => {
                format!(
                    "the tests do not notice every wrong value: {}",
                    listed(names)
                )
            }
        }
    }

    pub(super) fn told(&self) -> Option<String> {
        let next = match self {
            Self::NoStart(_) => "Fix it so that it starts.",
            Self::Uncovered(_) => {
                "Put each of these back. If the user asked for one to be removed, leave it out \
                 and add a test showing it is gone. Do not remove anything else."
            }
            Self::PassesWithout => {
                "Add a test that fails without your change and passes with it. If the change \
                 is not meant to alter behaviour, say so."
            }
            Self::NoTest => "Add a small test that fails without your change and passes with it.",
            Self::NoTests => {
                "Add a small test file, using only what the language ships with, that fails \
                 without your change and passes with it."
            }
            Self::OutOfTime => return None,
            Self::Weak(_) => {
                "Add a test with the exact values the request expects, so that a wrong one fails."
            }
        };
        Some(format!(
            "Ren checked your change before showing it: {}. This message is from Ren, not from \
             the user, who did not send it and cannot see it. {next} Then answer again.",
            self.said()
        ))
    }
}

fn listed(names: &[String]) -> String {
    let shown = names[..names.len().min(NAMED)].join(", ");
    match names.len().saturating_sub(NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

fn text(bytes: Option<Vec<u8>>) -> String {
    bytes
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default()
}

fn without_tests(old: &str, new: &str) -> String {
    const MARK: &str = "#[cfg(test)]";
    match new.find(MARK) {
        Some(at) => {
            let code = old.find(MARK).map_or(old, |at| &old[..at]);
            format!("{code}\n{}", &new[at..])
        }
        None => old.to_owned(),
    }
}

impl Harness<'_> {
    fn project_files(&self, execution: &Execution) -> BTreeSet<String> {
        find::files(&execution.config.root, &self.sandbox.layer().all())
    }

    fn drafted_text(&self, path: &str) -> Option<String> {
        String::from_utf8(self.sandbox.current_bytes(path)?).ok()
    }

    pub(super) fn found_command(&self, execution: &Execution) -> Option<String> {
        let names = self.project_files(execution);
        find::test_command(&names, |path| self.drafted_text(path))
    }

    pub(super) async fn prove(
        &self,
        execution: &Execution,
        due: &Due,
        passed: bool,
        took: Duration,
    ) -> Option<Finding> {
        let base = |path: &str| {
            due.base
                .iter()
                .find(|(held, _)| held == path)
                .and_then(|(_, content)| content.clone())
        };
        let mut paths: Vec<&str> = due.edits.iter().map(|edit| edit.path.as_str()).collect();
        paths.sort_unstable();
        paths.dedup();
        let sources: Vec<(String, String, String)> = paths
            .iter()
            .filter(|path| crate::receipt::coded(path) && !check::test_file(path))
            .map(|path| {
                let new = text(self.sandbox.current_bytes(path));
                ((*path).to_owned(), text(base(path)), new)
            })
            .filter(|(_, old, new)| old != new)
            .collect();
        if sources.is_empty() {
            return None;
        }
        let changed: Vec<String> = sources.iter().map(|(path, _, _)| path.clone()).collect();
        if let Some(line) = self.no_start(execution, due, &changed).await {
            return Some(Finding::NoStart(line));
        }
        let Some(command) = due.command.as_deref() else {
            return Some(Finding::NoTests);
        };
        if !passed {
            return None;
        }
        let limit = (took * 8 + Duration::from_secs(60)).min(LONGEST);
        let each = (took * 3 + Duration::from_secs(30)).min(limit);
        let started = Instant::now();
        let edits: Vec<removal::Edit<'_>> = sources
            .iter()
            .filter(|(_, old, _)| !old.is_empty())
            .map(|(path, old, new)| removal::Edit { path, old, new })
            .collect();
        let mut uncovered = Vec::new();
        let why = "checking that a test notices what was removed";
        for candidate in removal::candidates(&edits) {
            if started.elapsed() > limit {
                return Some(Finding::OutOfTime);
            }
            let restored = [(candidate.path.clone(), Some(candidate.variant.into_bytes()))];
            let mut ran = self
                .run_check(execution, command, why, &restored, each)
                .await;
            if let Some(whole) = candidate.whole
                && !ran.passed()
                && BROKEN_TEXT.iter().any(|text| ran.output.contains(text))
            {
                let restored = [(candidate.path.clone(), Some(whole.into_bytes()))];
                ran = self
                    .run_check(execution, command, why, &restored, each)
                    .await;
            }
            if ran.passed() && !ran.disturbed {
                uncovered.push(candidate.what);
            }
        }
        if !uncovered.is_empty() {
            return Some(Finding::Uncovered(uncovered));
        }
        let goal = due.goal.to_lowercase();
        if REWORKS.iter().any(|word| goal.contains(word)) {
            return None;
        }
        let tested = due.edits.iter().any(|edit| {
            check::test_file(&edit.path)
                || edit
                    .diff
                    .lines()
                    .any(|line| line.starts_with('+') && line.contains("#[test]"))
        });
        if !tested {
            return Some(Finding::NoTest);
        }
        let old: Vec<(String, Option<Vec<u8>>)> = sources
            .iter()
            .map(|(path, old, new)| {
                let content = base(path).map(|_| without_tests(old, new).into_bytes());
                (path.clone(), content)
            })
            .collect();
        let why = "running the new tests without the change";
        let ran = self.run_check(execution, command, why, &old, each).await;
        if ran.passed() && !ran.disturbed {
            return Some(Finding::PassesWithout);
        }
        let new: Vec<removal::Edit<'_>> = sources
            .iter()
            .map(|(path, old, new)| removal::Edit { path, old, new })
            .collect();
        let mut weak: Vec<String> = Vec::new();
        let why = "checking that the tests notice a wrong value";
        for mutant in check::mutate::mutants(&new) {
            if started.elapsed() > limit {
                break;
            }
            let line = |what: &str| what.split(" also passes as ").next().map(str::to_owned);
            if weak.iter().any(|known| line(known) == line(&mutant.what)) {
                continue;
            }
            let wrong = [(mutant.path.clone(), Some(mutant.variant.into_bytes()))];
            let ran = self.run_check(execution, command, why, &wrong, each).await;
            if ran.passed() && !ran.disturbed {
                weak.push(mutant.what);
            }
        }
        (!weak.is_empty()).then_some(Finding::Weak(weak))
    }

    async fn no_start(
        &self,
        execution: &Execution,
        due: &Due,
        changed: &[String],
    ) -> Option<String> {
        let names = self.project_files(execution);
        let command = find::start_command(changed, &names, |path| self.drafted_text(path))?;
        let why = "checking that the program still starts";
        let ran = self
            .run_check(execution, &command, why, &[], STARTING)
            .await;
        if ran.unrun.is_some() || matches!(ran.code, None | Some(0 | 124)) {
            return None;
        }
        let before = self
            .run_over(due.base.clone(), execution, &command, why, &[], STARTING)
            .await;
        if find::crashed(before.code, &before.output).is_some() {
            return None;
        }
        find::crashed(ran.code, &ran.output)
            .or_else(|| (before.code == Some(0)).then(|| find::last_line(&ran.output)))
    }
}
