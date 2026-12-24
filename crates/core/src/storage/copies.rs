use super::{Database, StorageError, copies};
use rusqlite::{Connection, params};
use std::path::{Path, PathBuf};

const ERASE: [(&str, &str); 9] = [
    (
        "note_sources",
        "DELETE FROM note_sources WHERE memory_id = ?1",
    ),
    (
        "learned_connections",
        "DELETE FROM learned_connections WHERE memory_id = ?1",
    ),
    (
        "knowledge_observations",
        "DELETE FROM knowledge_observations WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
    ),
    (
        "knowledge_pending",
        "DELETE FROM knowledge_pending WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
    ),
    (
        "knowledge_annotations",
        "DELETE FROM knowledge_annotations WHERE seq IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
    ),
    (
        "memory_text",
        "DELETE FROM memory_text WHERE rowid IN (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
    ),
    (
        "memory_revisions",
        "UPDATE memory_revisions SET content = '', topics = '' WHERE memory_id = ?1",
    ),
    (
        "evidence",
        "UPDATE evidence SET quote = NULL, source = '' WHERE memory_id = ?1",
    ),
    (
        "memories",
        "UPDATE memories SET content = '', normal = '', topics = '', status = 'forgotten' WHERE id = ?1",
    ),
];

fn erase(copy: &Path, notes: &[String], runs: &[String]) -> Result<(), rusqlite::Error> {
    let mut connection = Connection::open(copy)?;
    connection.pragma_update(None, "secure_delete", true)?;
    let has = |connection: &Connection, table: &str| {
        connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM sqlite_schema WHERE name = ?1)",
            [table],
            |row| row.get::<_, bool>(0),
        )
    };
    if !has(&connection, "memories")? {
        return Ok(());
    }
    let transaction = connection.transaction()?;
    transaction.execute(
        "INSERT INTO memory_text (memory_text, rank) VALUES ('secure-delete', 1)",
        [],
    )?;
    for (table, statement) in ERASE {
        if !has(&transaction, table)? {
            continue;
        }
        let mut statement = transaction.prepare(statement)?;
        for note in notes {
            statement.execute(params![note])?;
        }
    }
    for run in runs {
        transaction.execute("UPDATE runs SET withheld = 1 WHERE id = ?1", [run])?;
    }
    transaction.commit()
}

impl Database {
    /// Upgrade backups keep everything except what has since been forgotten.
    pub(super) fn erase_forgotten_from_copies(&mut self) -> Result<(), StorageError> {
        let Some(path) = self.connection.path().map(PathBuf::from) else {
            return Ok(());
        };
        let kept = copies(&path);
        if kept.is_empty() {
            return Ok(());
        }
        let column = |query: &str| -> Result<Vec<String>, StorageError> {
            let mut statement = self.connection.prepare(query)?;
            let found = statement
                .query_map([], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            Ok(found)
        };
        let notes = column("SELECT id FROM memories WHERE status = 'forgotten'")?;
        if notes.is_empty() {
            return Ok(());
        }
        let runs = column("SELECT id FROM runs WHERE withheld = 1")?;
        for copy in kept {
            if erase(&copy, &notes, &runs).is_err() {
                std::fs::remove_file(&copy)
                    .map_err(|source| StorageError::File { path: copy, source })?;
            }
        }
        Ok(())
    }
}
