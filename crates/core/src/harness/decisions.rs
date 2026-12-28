use super::{Harness, RunError};
use crate::{
    model::ToolCall,
    storage::{Choice, KnownFiles, Named},
    tool::{Sandbox, digest, hidden},
};
use protocol::{OperationId, ToolStatus};
use serde_json::Value;

const RULE_FILES: [&str; 3] = ["AGENTS.md", "CLAUDE.md", "CONTRIBUTING.md"];
const MOST_NAMED: usize = 20;

impl Harness<'_> {
    pub(super) async fn note(
        &self,
        execution: &crate::storage::Execution,
        operation: OperationId,
        call: &ToolCall,
    ) -> Result<(), RunError> {
        self.publish_tool(execution.run, &call.summary(), ToolStatus::Started);
        let known = self.read(execution, |db, e| db.known_files(e)).await?;
        let (sandbox, arguments) = (self.sandbox.clone(), call.arguments.clone());
        let (mut choices, rules) = tokio::task::spawn_blocking(move || {
            let rules: Vec<(&str, String)> = RULE_FILES
                .into_iter()
                .filter_map(|name| {
                    let bytes = sandbox.disk(name).ok().flatten()?;
                    Some((name, String::from_utf8(bytes).ok()?))
                })
                .collect();
            (parsed(&sandbox, &known, &arguments), rules)
        })
        .await
        .map_err(|error| RunError::Failed(error.to_string()))?;
        for choice in &mut choices {
            let written = [&mut choice.choice, &mut choice.instead_of, &mut choice.why];
            for text in written.into_iter().chain(&mut choice.quote) {
                *text = hidden(&self.clean(text));
            }
        }
        let call_id = call.id.clone();
        let empty = choices.is_empty();
        let noted = self
            .read(execution, move |db, e| {
                if empty {
                    let why = "error: give each as {\"choices\": [{\"choice\": \"...\"}]}";
                    db.finish_tool(e, operation, &call_id, false, why)?;
                    return Ok(false);
                }
                db.note_decisions(e, operation, &call_id, &choices, &rules)
            })
            .await?;
        let status = if noted {
            ToolStatus::Succeeded
        } else {
            ToolStatus::Failed
        };
        self.publish_tool(execution.run, &call.summary(), status);
        Ok(())
    }
}

fn parsed(sandbox: &Sandbox, known: &KnownFiles, arguments: &Value) -> Vec<Choice> {
    let listed = arguments["choices"].as_array().map(Vec::as_slice);
    let items = listed.unwrap_or(std::slice::from_ref(arguments));
    let text = |item: &Value, name: &str| item[name].as_str().unwrap_or_default().to_owned();
    let flag = |item: &Value, name: &str| {
        item[name].as_bool() == Some(true) || item[name].as_str() == Some("true")
    };
    items
        .iter()
        .filter(|item| !text(item, "choice").trim().is_empty())
        .map(|item| Choice {
            choice: text(item, "choice"),
            skipped: flag(item, "skipped"),
            instead_of: text(item, "instead_of"),
            why: text(item, "why"),
            unclear: flag(item, "unclear"),
            quote: item["quote"].as_str().map(str::to_owned),
            files: named(sandbox, known, item),
        })
        .collect()
}

fn named(sandbox: &Sandbox, known: &KnownFiles, item: &Value) -> Vec<Named> {
    let mut found = Vec::new();
    for (field, covers) in [("files", true), ("relied_on", false)] {
        let paths = match &item[field] {
            Value::Array(paths) => paths.iter().filter_map(Value::as_str).collect(),
            Value::String(path) => vec![path.as_str()],
            _ => Vec::new(),
        };
        for path in paths.into_iter().take(MOST_NAMED) {
            let Ok(path) = sandbox.editable(path) else {
                continue;
            };
            let content = sandbox.current_bytes(&path);
            let drafted = sandbox.layer().all().iter().any(|(held, _)| *held == path);
            let seen = if covers {
                content.is_some() || drafted
            } else {
                read(sandbox, known, &path)
            };
            if seen {
                found.push(Named {
                    hash: content.as_deref().map(digest),
                    path,
                    covers,
                });
            }
        }
    }
    found
}

fn read(sandbox: &Sandbox, known: &KnownFiles, path: &str) -> bool {
    known.last(path).is_some()
        || known.since(None).any(|(arguments, _)| {
            let named: Value = serde_json::from_str(arguments).unwrap_or_default();
            crate::kept::folder(sandbox, &named).as_deref() == Some(path)
        })
}
