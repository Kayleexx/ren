use super::{Database, StorageError, Tx, kept, memory, objective::needle, parse_id, trust};
use crate::tool::{Sandbox, Tool};
use protocol::{RunId, WorkspaceId, state::RunState};
use rusqlite::{Row, params};
use std::collections::{BTreeMap, BTreeSet};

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
    for run in runs {
        for read in kept::reads(tx, parse_id((*run).to_owned())?)? {
            if read.tool != Tool::ReadFile.name() {
                continue;
            }
            let copied = Some(&wanted).filter(|wanted| !wanted.is_empty());
            let found = copied
                .and_then(|wanted| crate::quote::widened(&read.before, wanted))
                .or_else(|| trust::backing(&read.before, quote));
            if let Some(found) = found {
                tx.execute(
                    "INSERT OR IGNORE INTO note_sources (memory_id, arguments, quote)
                     VALUES (?1, ?2, ?3)",
                    params![note, read.arguments, found],
                )?;
            }
        }
    }
    Ok(())
}

const SOURCES: &str = "SELECT m.id, s.arguments, s.quote, m.stale FROM memories m
    JOIN note_sources s ON s.memory_id = m.id";

fn source(row: &Row<'_>) -> rusqlite::Result<NoteSource> {
    Ok(NoteSource {
        note: row.get(0)?,
        arguments: row.get(1)?,
        quote: row.get(2)?,
        stale: row.get(3)?,
    })
}

pub(crate) fn moved(sandbox: &Sandbox, sources: &[NoteSource]) -> Vec<(String, bool)> {
    let read_file = Tool::ReadFile.name();
    let unknown: BTreeSet<&str> = sources
        .iter()
        .filter(|source| !crate::kept::reachable(sandbox, read_file, &source.arguments))
        .map(|source| source.note.as_str())
        .collect();
    let mut holds = BTreeMap::new();
    for source in sources {
        if !unknown.contains(source.note.as_str()) {
            let (_, held) = holds.entry(&source.note).or_insert((source.stale, false));
            *held |= crate::kept::still_says(sandbox, &source.arguments, &source.quote);
        }
    }
    holds
        .into_iter()
        .filter(|(_, (stale, held))| stale == held)
        .map(|(note, (stale, _))| (note.clone(), !stale))
        .collect()
}

impl Database {
    pub fn workspace_sources(
        &self,
        workspace: WorkspaceId,
    ) -> Result<Vec<NoteSource>, StorageError> {
        let found = self
            .connection
            .prepare_cached(&format!(
                "{SOURCES} WHERE m.workspace_id = ?1 AND m.status = 'current'
                 ORDER BY m.updated_at DESC, m.id LIMIT ?2"
            ))?
            .query_map(params![workspace.to_string(), MAX_CHECKED], source)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(found)
    }

    pub fn note_sources(&self, run: RunId) -> Result<Vec<NoteSource>, StorageError> {
        let found = self
            .connection
            .prepare_cached(&format!(
                "{SOURCES} JOIN runs r ON r.id = ?1 AND r.status = ?2
                 JOIN sessions x ON x.id = r.session_id
                 JOIN agents a ON a.id = x.agent_id AND a.workspace_id = m.workspace_id
                 WHERE (m.agent_id = a.id OR m.agent_id IS NULL) AND m.status = 'current'
                 ORDER BY m.updated_at DESC, m.id LIMIT ?3"
            ))?
            .query_map(
                params![run.to_string(), RunState::Running.as_str(), MAX_CHECKED],
                source,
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
