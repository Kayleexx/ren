use super::{
    Database, Execution, StorageError, Tx,
    execution::owned,
    notice,
    policy::{grant_key, permission_of},
};
use crate::tool::{Reference, Tool, references};
use protocol::{Permission, RunId};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attached {
    pub reference: Reference,
    pub content: String,
}

impl Attached {
    pub fn label(&self) -> String {
        self.reference.label()
    }

    pub(super) fn arguments(&self) -> serde_json::Value {
        self.reference.arguments()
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
    pub fn unread_attachments(
        &mut self,
        execution: &Execution,
    ) -> Result<Vec<Reference>, StorageError> {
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
            let found = if unread {
                references(&input)
            } else {
                Vec::new()
            };
            if found.is_empty() || !may_read(tx, execution)? {
                return Ok(Vec::new());
            }
            Ok(found)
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
