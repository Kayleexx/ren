use super::{Harness, RunError, changed, output_limit};
use crate::{
    model::ToolCall,
    storage::{Execution, KnownFiles, Observed, Owner, StorageError, ToolRequest},
    tool::{self, CHANGED, Effect, Sandbox, Tool},
};
use protocol::{InvocationId, OperationId, ToolStatus};

impl Harness<'_> {
    pub(super) async fn propose(
        &self,
        execution: &Execution,
        invocation: InvocationId,
        request: &mut ToolRequest,
    ) -> Result<(), RunError> {
        request.effect = Effect::ReadOnly;
        let id = request.call.id.clone();
        let known = self
            .read(execution, move |db, e| {
                Ok(match db.proposed(e, invocation, &id)? {
                    true => None,
                    false => Some(db.known_files(e)?),
                })
            })
            .await?;
        let Some(known) = known else {
            return Ok(());
        };
        let (sandbox, call) = (self.sandbox.clone(), request.call.clone());
        let limit = output_limit(&execution.config);
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let began = execution.began;
        let staged = tokio::task::spawn_blocking(move || {
            tool::stage(&sandbox, &call, |path| {
                has_read(&sandbox, &keys, &known, path, limit).map_err(|reason| {
                    match sandbox.saved_since(path, began) {
                        true => CHANGED.to_owned(),
                        false => reason,
                    }
                })
            })
        })
        .await
        .map_err(|error| RunError::Failed(error.to_string()))?;
        match staged {
            Ok(staged) => request.edit = Some(Box::new(staged)),
            Err(reason) => request.refusal = Some(reason),
        }
        Ok(())
    }

    pub(super) async fn edit(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        self.baseline(execution).await?;
        self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
        let (store, sandbox) = (self.store.clone(), self.sandbox.clone());
        let execution_ = execution.clone();
        let argument = |name: &str| call.arguments[name].as_str().unwrap_or_default();
        let (path, to) = (argument("path").to_owned(), argument("to").to_owned());
        let written = tokio::spawn(async move {
            let named = |path: String| sandbox.editable(&path).unwrap_or(path);
            let (at, source) = match to.is_empty() {
                true => (named(path), None),
                false => (named(to), Some(named(path))),
            };
            let layer = sandbox.clone();
            let (disk, moved) = tokio::task::spawn_blocking(move || {
                let moved = source.and_then(|source| layer.disk(&source).ok().flatten());
                (layer.disk(&at).ok().flatten(), moved)
            })
            .await
            .map_err(|_| StorageError::Superseded)?;
            let made = store
                .call(move |db| db.draft_edit(&execution_, operation, disk, moved))
                .await?;
            let succeeded = made.is_some();
            for (path, content) in made.into_iter().flatten() {
                sandbox.layer().put(&path, content);
            }
            Ok::<_, StorageError>(succeeded)
        })
        .await
        .map_err(|error| RunError::Failed(error.to_string()))??;
        let status = if written {
            ToolStatus::Succeeded
        } else {
            ToolStatus::Failed
        };
        self.publish_tool(execution.run, &call.summary(), status);
        Ok(())
    }
}

fn has_read(
    sandbox: &Sandbox,
    keys: &[String],
    known: &KnownFiles,
    path: &str,
    limit: usize,
) -> Result<(), String> {
    let last = known.last(path);
    let mut reads: Vec<(serde_json::Value, bool)> = Vec::new();
    for (arguments, before) in known.since(last) {
        let named: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
        if crate::kept::folder(sandbox, &named).as_deref() != Some(path) {
            continue;
        }
        let observed = Observed {
            tool: Tool::ReadFile.name().to_owned(),
            arguments: arguments.to_owned(),
            before: before.to_owned(),
            at: 0,
            owner: Owner::Request,
            edited: Vec::new(),
        };
        let holds = !changed(sandbox, keys, &observed, limit);
        if holds {
            let whole = ["offset", "limit", "byte"]
                .iter()
                .all(|part| named.get(*part).is_none());
            reads.retain(|(earlier, held)| *held || !(whole || *earlier == named));
        }
        reads.push((named, holds));
    }
    if reads.iter().any(|(_, holds)| !holds) {
        return Err(CHANGED.to_owned());
    }
    match last {
        _ if !reads.is_empty() => Ok(()),
        Some(edit) if sandbox.holds(path, &edit.after) => Ok(()),
        Some(_) => Err(CHANGED.to_owned()),
        None => Err("read the file first, then change it".to_owned()),
    }
}
