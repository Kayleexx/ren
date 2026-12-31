use super::{Harness, RunError, output_limit};
use crate::{
    check::{self, Commanded, Limits, Place},
    guard::{HELD_KEY, NOT_SENT},
    model::ToolCall,
    storage::{Execution, Finished, Proof, three_way},
    tool::{Sandbox, Taken, Took},
};
use protocol::{OperationId, ToolStatus, Update};
use std::{path::PathBuf, time::SystemTime};

const LISTED: usize = 10;
const CACHES: [&str; 5] = [
    ".pytest_cache",
    "__pycache__",
    ".mypy_cache",
    ".ruff_cache",
    ".cache",
];
const UNREACHED: [&str; 7] = [
    "EAI_AGAIN",
    "ENOTFOUND",
    "Could not resolve",
    "name resolution",
    "NameResolutionError",
    "Network is unreachable",
    "failed to lookup address",
];

impl Harness<'_> {
    pub(super) async fn command(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        self.baseline(execution).await?;
        self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
        let limit = output_limit(&execution.config);
        let began = execution.began;
        let asked = call.arguments["packages"].as_bool() == Some(true);
        let line = call.arguments["command"]
            .as_str()
            .unwrap_or_default()
            .trim();
        let mut ran_on = String::new();
        let done = if line.is_empty() {
            Err("name the command to run".to_owned())
        } else if asked && crate::guard::keyed(line) {
            Err(format!(
                "{NOT_SENT}{HELD_KEY}, and this command has network access"
            ))
        } else {
            let home = std::env::var_os("HOME").map(PathBuf::from);
            let drafted = self.sandbox.layer().all();
            ran_on = crate::receipt::draft_hash(&drafted);
            let place = Place {
                project: &execution.config.root,
                data_dir: self.sandbox.data_dir(),
                home: home.as_deref(),
                overrides: &drafted,
                pinned: &[],
            };
            let reason = Some(format!("running {line}"));
            self.hub.publish(execution.run, Update::Waiting { reason });
            let forwarder = asked.then(std::env::current_exe).transpose();
            let sandbox = self.sandbox.clone();
            let passed = move |path: &str, folder| match cache(path) {
                true => Some(Took::Ignored),
                false => sandbox.passed_over(path, folder),
            };
            match forwarder {
                Ok(forwarder) => {
                    let forwarder = forwarder.as_deref();
                    check::command(line, place, Limits::default(), forwarder, passed).await
                }
                Err(_) => Err("package downloads could not be set up".to_owned()),
            }
        };
        self.hub
            .publish(execution.run, Update::Waiting { reason: None });
        let started = done
            .as_ref()
            .ok()
            .filter(|done| done.ran.unrun.is_none())
            .and_then(|done| Some((done.ran.code, done.ran.mark?)));
        let unlimited = done
            .as_ref()
            .is_ok_and(|done| done.ran.unrun.is_none() && done.ran.unlimited);
        let summary = match unlimited {
            true => format!("{} (no memory limit)", call.summary()),
            false => call.summary(),
        };
        let mut unkept = None;
        let (succeeded, output, Taking { files, clashed }) = match done {
            Err(reason) => (false, format!("error: {reason}"), Taking::default()),
            Ok(done) => {
                let keeps = self
                    .read(execution, |db, e| db.keeps_changes(e.run))
                    .await?;
                let sandbox = self.sandbox.clone();
                let (succeeded, mut said, taken, left) = tokio::task::spawn_blocking(move || {
                    reported(&sandbox, done, began, keeps, limit)
                })
                .await
                .map_err(|error| RunError::Failed(error.to_string()))?;
                if !succeeded && !asked && UNREACHED.iter().any(|sign| said.contains(sign)) {
                    said.push_str(
                        "\n[no network in the box; to download packages, run it again with \
                         packages set to true]",
                    );
                }
                unkept = left;
                (succeeded, said, taken)
            }
        };
        let output = self.clean(&self.sandbox.shown(&output));
        let call_id = call.id.clone();
        let proof = started.map(|(code, project_mark)| Proof {
            command: crate::tool::hidden(&self.clean(line)),
            code,
            ran_on,
            changed: files.len(),
            project_mark,
            unkept,
            unlimited,
        });
        let made = self
            .read(execution, move |db, e| {
                let finished = Finished {
                    call_id: &call_id,
                    succeeded,
                    output: &output,
                    files: &files,
                    clashed: &clashed,
                    proof,
                };
                db.draft_command(e, operation, finished)
            })
            .await?;
        for (path, content) in made {
            self.sandbox.layer().put(&path, content);
        }
        let status = if succeeded {
            ToolStatus::Succeeded
        } else {
            ToolStatus::Failed
        };
        self.publish_tool(execution.run, &summary, status);
        Ok(())
    }
}

#[derive(Default)]
struct Taking {
    files: Vec<Taken>,
    clashed: Vec<Taken>,
}

fn reported(
    sandbox: &Sandbox,
    done: Commanded,
    began: SystemTime,
    keeps: bool,
    room: usize,
) -> (bool, String, Taking, Option<String>) {
    let ran = done.ran;
    if let Some(reason) = ran.unrun {
        return (false, format!("error: {reason}"), Taking::default(), None);
    }
    let mut taking = Taking::default();
    let mut joined = Vec::new();
    let mut left: Vec<String> = done
        .left
        .into_iter()
        .map(|(path, why)| format!("{path} ({why})"))
        .chain(done.built)
        .collect();
    for mut made in done.made.into_iter().filter(|made| !cache(&made.path)) {
        let held = done
            .before
            .get(&made.path)
            .filter(|_| !sandbox.drafted(&made.path));
        let now = held.map(|_| sandbox.disk(&made.path));
        let meanwhile = matches!(
            (held, &now),
            (Some(held), Some(Ok(now))) if now.as_ref() != Some(held)
        );
        let mut apart = meanwhile || sandbox.saved_since(&made.path, began);
        if meanwhile
            && let Some(Ok(now)) = &now
            && let Some(both) = three_way(
                held.map(Vec::as_slice),
                made.content.as_deref(),
                now.as_deref(),
            )
        {
            made.content = both;
            apart = false;
            joined.push(made.path.clone());
        }
        let lost = match sandbox.mode(&made.path) {
            _ if made.content.is_none() => None,
            Some(mode) => (mode != made.mode).then_some("a change of permissions"),
            None => (made.mode & 0o111 != 0).then_some("its run permission"),
        };
        let taken = sandbox.taken(&made.path, made.content, made.mode & 0o111 != 0);
        if let Some(lost) = lost
            && matches!(taken, Ok(Took::Kept(_) | Took::Same))
        {
            left.push(format!("{} ({lost})", made.path));
        }
        match taken {
            Ok(Took::Kept(file)) if apart => taking.clashed.push(*file),
            Ok(Took::Kept(file)) => taking.files.push(*file),
            Ok(Took::Same | Took::Ignored) => {}
            Ok(Took::Built(folder)) if !left.contains(&folder) => left.push(folder),
            Ok(Took::Built(_)) => {}
            Err(reason) => left.push(format!("{} ({reason})", made.path)),
        }
    }
    let mut said = match ran.code {
        Some(0) => String::new(),
        Some(code) => format!("exit status {code}\n"),
        None => "stopped at a limit; nothing it changed was kept\n".to_owned(),
    };
    let output = ran.output.trim_end();
    let mut from = output.len().saturating_sub(room.saturating_sub(1024));
    while !output.is_char_boundary(from) {
        from += 1;
    }
    if from > 0 {
        said.push_str("[earlier output dropped]\n");
    }
    said.push_str(&output[from..]);
    if !(taking.files.is_empty() && taking.clashed.is_empty()) && !keeps {
        said.push_str("\n[file changes not kept: you may not edit files]");
        taking = Taking::default();
        joined.clear();
    }
    if !joined.is_empty() {
        let joined: Vec<&str> = joined.iter().map(String::as_str).collect();
        said.push_str(&format!(
            "\n[saved while this ran, and both changes are kept: {}]",
            listed(&joined)
        ));
    }
    if !taking.files.is_empty() {
        let changed: Vec<&str> = taking.files.iter().map(|file| file.path.as_str()).collect();
        said.push_str(&format!("\n[waiting for review: {}]", listed(&changed)));
    }
    let unkept = (!left.is_empty()).then(|| {
        let left: Vec<&str> = left.iter().map(String::as_str).collect();
        listed(&left)
    });
    if let Some(unkept) = &unkept {
        said.push_str(&format!("\n[not kept: {unkept}]"));
    }
    (ran.code == Some(0), said, taking, unkept)
}

fn cache(path: &str) -> bool {
    path.split('/').any(|part| CACHES.contains(&part))
}

fn listed(names: &[&str]) -> String {
    let shown = names[..names.len().min(LISTED)].join(", ");
    match names.len().saturating_sub(LISTED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}
