use super::{
    Database, Execution, StorageError, Tx,
    continuation::{self, Unfinished},
    execution::owned,
    freshness, notice, parse_id,
    policy::{grant_key, permission_of},
};
use crate::tool::{MAX_REFERENCES, Reference, Tool, references};
use protocol::{Permission, RunId};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attached {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reference: Option<Reference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step: Option<Step>,
    pub content: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub tool: String,
    pub arguments: String,
}

#[derive(Debug, Default)]
pub struct Unread {
    pub references: Vec<Reference>,
    pub unfinished: Option<Unfinished>,
}

impl Attached {
    pub fn label(&self) -> String {
        match (&self.reference, &self.step) {
            (Some(reference), _) => reference.label(),
            (None, Some(step)) => format!("{} {}", step.tool, step.arguments),
            (None, None) => "the unfinished task".to_owned(),
        }
    }

    pub(super) fn observed(&self) -> Option<(String, String)> {
        match (&self.reference, &self.step) {
            (Some(reference), _) => Some((
                Tool::ReadFile.name().to_owned(),
                reference.arguments().to_string(),
            )),
            (None, Some(step)) if freshness::FILE_TOOLS.contains(&step.tool.as_str()) => {
                Some((step.tool.clone(), step.arguments.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn report(&self) -> Option<RunId> {
        let step = self.step.as_ref()?;
        if step.tool != Tool::Delegate.name() {
            return None;
        }
        parse_id(step.arguments.clone()).ok()
    }
}

pub(super) fn attached(connection: &Connection, run: RunId) -> Result<Vec<Attached>, StorageError> {
    let stored: Option<String> = connection.query_row(
        "SELECT attached FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    Ok(match stored {
        Some(json) => serde_json::from_str(&json)?,
        None => Vec::new(),
    })
}

impl Database {
    pub fn unread_attachments(&mut self, execution: &Execution) -> Result<Unread, StorageError> {
        let run = execution.run.to_string();
        self.write(|tx| {
            owned(tx, execution)?;
            let (input, unread): (String, bool) = tx.query_row(
                "SELECT input, attached IS NULL AND (parent_run IS NULL
                     OR (SELECT asked FROM runs p WHERE p.id = runs.parent_run))
                 FROM runs WHERE id = ?1",
                [&run],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if !unread {
                return Ok(Unread::default());
            }
            let mut found = references(&input);
            found.truncate(MAX_REFERENCES);
            if !found.is_empty() && !may_read(tx, execution)? {
                found.clear();
            }
            Ok(Unread {
                references: found,
                unfinished: continuation::unfinished(tx, execution, &input)?,
            })
        })
    }

    pub fn store_attachments(
        &mut self,
        execution: &Execution,
        files: &[Attached],
    ) -> Result<(), StorageError> {
        let json = serde_json::to_string(files)?;
        self.write(|tx| {
            owned(tx, execution)?;
            tx.execute(
                "UPDATE runs SET attached = ?2 WHERE id = ?1",
                params![execution.run.to_string(), json],
            )?;
            Ok(())
        })
    }
}

fn may_read(tx: &Tx<'_>, execution: &Execution) -> Result<bool, StorageError> {
    let agent: String = tx.query_row(
        "SELECT agent_id FROM sessions WHERE id = ?1",
        [execution.session.to_string()],
        |row| row.get(0),
    )?;
    let tool = Tool::ReadFile.name();
    if permission_of(tx, &agent, tool)? == Permission::Deny {
        return Ok(false);
    }
    notice::depend(tx, execution.run, &grant_key(&agent, tool))?;
    Ok(true)
}
