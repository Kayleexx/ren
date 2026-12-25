use super::{Database, StorageError, Tx, memory, objective::needle};
use crate::tool::Tool;
use protocol::{RunId, state::RunState};
use rusqlite::params;

const MAX_CHECKED: u32 = 64;

#[derive(Clone, Debug)]
pub struct NoteSource {
    pub note: String,
    pub arguments: String,
    pub quote: String,
    pub stale: bool,
}

pub(super) fn link(
    tx: &Tx<'_>,
    note: &str,
    runs: &[&str],
    quote: &str,
) -> Result<(), StorageError> {
    let wanted = needle(quote);
    if wanted.is_empty() {
        return Ok(());
    }
    let mut statement = tx.prepare_cached(
        "SELECT o.arguments_json, o.outcome_json FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.tool = ?2 AND o.status = 'succeeded' AND o.superseded = 0",
    )?;
    for run in runs {
        let reads = statement
            .query_map(params![run, Tool::ReadFile.name()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (arguments, outcome) in reads {
            let outcome: String = serde_json::from_str(&outcome)?;
            if let Some(quote) = crate::quote::widened(&outcome, &wanted) {
                tx.execute(
                    "INSERT OR IGNORE INTO note_sources (memory_id, arguments, quote)
                     VALUES (?1, ?2, ?3)",
                    params![note, arguments, quote],
                )?;
            }
        }
    }
    Ok(())
}

impl Database {
    pub fn note_sources(&self, run: RunId) -> Result<Vec<NoteSource>, StorageError> {
        let found = self
            .connection
            .prepare_cached(
                "SELECT m.id, s.arguments, s.quote, m.stale FROM runs r
                 JOIN sessions x ON x.id = r.session_id JOIN agents a ON a.id = x.agent_id
                 JOIN memories m ON m.workspace_id = a.workspace_id
                     AND (m.agent_id = a.id OR m.agent_id IS NULL) AND m.status = 'current'
                 JOIN note_sources s ON s.memory_id = m.id
                 WHERE r.id = ?1 AND r.status = ?2 ORDER BY m.updated_at DESC, m.id LIMIT ?3",
            )?
            .query_map(
                params![run.to_string(), RunState::Running.as_str(), MAX_CHECKED],
                |row| {
                    Ok(NoteSource {
                        note: row.get(0)?,
                        arguments: row.get(1)?,
                        quote: row.get(2)?,
                        stale: row.get(3)?,
                    })
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(found)
    }

    pub fn set_stale(&mut self, notes: &[(String, bool)]) -> Result<(), StorageError> {
        self.write(|tx| {
            for (id, stale) in notes {
                let changed = tx.execute(
                    "UPDATE memories SET stale = ?2 WHERE id = ?1 AND stale != ?2",
                    params![id, stale],
                )?;
                if changed > 0 {
                    memory::touched(tx, id)?;
                }
            }
            Ok(())
        })
    }
}
