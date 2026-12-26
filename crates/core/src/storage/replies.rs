use super::{Database, StorageError, Tx};
use protocol::{InvocationId, RunId, state::RunState};
use rusqlite::{OptionalExtension, params};

const MAX_BYTES: i64 = 256 * 1024;

#[derive(Clone, Debug)]
pub struct Written {
    pub run: RunId,
    pub invocation: InvocationId,
    pub at: usize,
    pub text: String,
}

impl Database {
    pub fn save_replies(&mut self, written: &[Written]) -> Result<(), StorageError> {
        self.write(|tx| written.iter().try_for_each(|part| save(tx, part)))
    }

    pub fn unfinished_reply(&self, run: RunId) -> Result<Option<String>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT content FROM unfinished_replies WHERE run_id = ?1 ORDER BY at",
        )?;
        let parts = statement
            .query_map([run.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<String, _>>()?;
        Ok((!parts.trim().is_empty()).then_some(parts))
    }
}

fn save(tx: &Tx<'_>, part: &Written) -> Result<(), StorageError> {
    let (run, invocation) = (part.run.to_string(), part.invocation.to_string());
    let open: bool = tx
        .prepare_cached(
            "SELECT status IN ('intent', 'interrupted') FROM model_invocations WHERE id = ?1",
        )?
        .query_row([&invocation], |row| row.get(0))
        .optional()?
        .unwrap_or(false);
    if !open {
        return Ok(());
    }
    if part.at == 0 {
        forget(tx, &run)?;
    }
    let so_far: i64 = tx
        .prepare_cached(
            "SELECT coalesce(max(at + length(CAST(content AS BLOB))), 0) FROM unfinished_replies
             WHERE run_id = ?1 AND invocation_id = ?2",
        )?
        .query_row([&run, &invocation], |row| row.get(0))?;
    if so_far != part.at as i64 || so_far >= MAX_BYTES {
        return Ok(());
    }
    tx.prepare_cached(
        "INSERT INTO unfinished_replies (run_id, at, invocation_id, content)
         VALUES (?1, ?2, ?3, ?4)",
    )?
    .execute(params![run, so_far, invocation, part.text])?;
    Ok(())
}

pub(super) fn forget(tx: &Tx<'_>, run: &str) -> Result<(), StorageError> {
    tx.prepare_cached("DELETE FROM unfinished_replies WHERE run_id = ?1")?
        .execute([run])?;
    Ok(())
}

pub(super) const fn shown(status: RunState) -> bool {
    matches!(status, RunState::Cancelled | RunState::Failed)
}
