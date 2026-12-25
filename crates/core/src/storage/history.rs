use super::{
    Database, Execution, Observed, StorageError, Tx, attach::attached, execution::owned, freshness,
    parse_id,
};
use crate::tool::Tool;
use protocol::{Permission, RunId};
use rusqlite::params;

const DATA_TOOLS: [Tool; 6] = [
    Tool::ReadFile,
    Tool::ListFiles,
    Tool::SearchFiles,
    Tool::RecallMemory,
    Tool::Delegate,
    Tool::SharedMemory,
];
const EARLIER_SUMMARIES: usize = super::snapshot::MAX_EARLIER;

pub(super) fn any_denied(tx: &Tx<'_>) -> Result<bool, StorageError> {
    Ok(tx
        .prepare_cached("SELECT EXISTS (SELECT 1 FROM grants WHERE permission = ?1)")?
        .query_row([Permission::Deny.as_str()], |row| row.get(0))?)
}

fn denied(tx: &Tx<'_>, agent: &str) -> Result<Vec<String>, StorageError> {
    let mut statement =
        tx.prepare_cached("SELECT tool FROM grants WHERE agent_id = ?1 AND permission = ?2")?;
    let tools = statement
        .query_map([agent, Permission::Deny.as_str()], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(tools
        .into_iter()
        .filter(|tool| DATA_TOOLS.iter().any(|data| data.name() == tool))
        .collect())
}

pub(super) fn barred(tx: &Tx<'_>, reader: &str, run: RunId) -> Result<bool, StorageError> {
    let author: String = tx.query_row(
        "SELECT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let mut refused = denied(tx, reader)?;
    refused.extend(denied(tx, &author)?);
    if refused.is_empty() {
        return Ok(false);
    }
    let shared = Tool::SharedMemory.name();
    if refused.iter().any(|tool| tool == shared)
        && tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM run_dependencies
                 WHERE run_id = ?1 AND key LIKE 'grant:%:' || ?2)",
            params![run.to_string(), shared],
            |row| row.get(0),
        )?
    {
        return Ok(true);
    }
    let mut family = vec![run];
    let mut next = 0;
    while let Some(&member) = family.get(next) {
        next += 1;
        let mut statement = tx.prepare_cached(
            "SELECT DISTINCT o.tool FROM tool_operations o JOIN tasks t ON t.id = o.task_id
             WHERE t.run_id = ?1 AND o.status = 'succeeded'",
        )?;
        let mut used = statement
            .query_map([member.to_string()], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        for carried in attached(tx, member)? {
            if let Some(child) = carried.report() {
                family.push(child);
                used.push(Tool::Delegate.name().to_owned());
            }
            used.extend(carried.observed().map(|(tool, _)| tool));
        }
        if used.iter().any(|tool| refused.contains(tool)) {
            return Ok(true);
        }
        let mut statement = tx.prepare_cached("SELECT id FROM runs WHERE parent_run = ?1")?;
        let children = statement
            .query_map([member.to_string()], |row| row.get(0))?
            .collect::<Result<Vec<String>, _>>()?;
        for child in children {
            family.push(parse_id(child)?);
        }
    }
    Ok(false)
}

pub(super) fn outdated(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx
        .prepare_cached("SELECT outdated FROM runs WHERE id = ?1")?
        .query_row([run.to_string()], |row| row.get(0))?)
}

impl Database {
    pub fn earlier_observations(
        &mut self,
        execution: &Execution,
        history_bytes: usize,
    ) -> Result<Vec<(RunId, Vec<Observed>)>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let agent: String = tx.query_row(
                "SELECT agent_id FROM sessions WHERE id = ?1",
                [execution.session.to_string()],
                |row| row.get(0),
            )?;
            let mut statement = tx.prepare_cached(
                "SELECT id FROM sessions WHERE agent_id = ?1 AND delegated = 0
                 ORDER BY id = ?2 DESC, opened DESC, rowid DESC LIMIT 2",
            )?;
            let sessions = statement
                .query_map([&agent, &execution.session.to_string()], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            let mut runs = Vec::new();
            for (index, session) in sessions.iter().enumerate() {
                let mut statement = tx.prepare_cached(
                    "SELECT r.id, (SELECT coalesce(sum(length(m.content)), 0)
                         FROM session_messages m WHERE m.run_id = r.id AND m.superseded = 0)
                     FROM runs r WHERE r.session_id = ?1 AND r.status = 'completed'
                       AND r.outdated = 0 AND r.withheld = 0 ORDER BY r.rowid DESC LIMIT ?2",
                )?;
                let found = statement
                    .query_map(params![session, EARLIER_SUMMARIES as i64 * 50], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                if index == 0 && session == &execution.session.to_string() {
                    let mut bytes = 0;
                    for (run, size) in found {
                        if bytes > history_bytes {
                            break;
                        }
                        bytes += size.unsigned_abs() as usize;
                        runs.push(run);
                    }
                } else {
                    runs.extend(
                        found
                            .into_iter()
                            .take(EARLIER_SUMMARIES)
                            .map(|(run, _)| run),
                    );
                }
            }
            let mut found = Vec::new();
            for run in runs {
                let run: RunId = parse_id(run)?;
                if barred(tx, &agent, run)? {
                    continue;
                }
                if !freshness::completed_holds(tx, run)? {
                    mark(tx, run)?;
                    continue;
                }
                let mut observed = freshness::observed(tx, run)?;
                freshness::edited_by(tx, &[run, execution.run], &mut observed)?;
                if !observed.is_empty() {
                    found.push((run, observed));
                }
            }
            Ok(found)
        })
    }

    pub fn mark_outdated(
        &mut self,
        execution: &Execution,
        runs: &[RunId],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            runs.iter().try_for_each(|run| mark(tx, *run))
        })
    }
}

fn mark(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE runs SET outdated = 1 WHERE id = ?1",
        [run.to_string()],
    )?;
    Ok(())
}
