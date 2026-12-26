use super::{Database, StorageError, parse_id, runs::submit_in};
use crate::clock::{Clock, SystemClock};
use protocol::{
    AgentId, Budget, ErrorKind, EventKind, ModelSettings, Preset, RequestId, RunId, TaskText,
    Timestamp, WorkspaceId,
};
use rusqlite::params;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const EACH: usize = 3;
const ALL: u32 = 20;
const FLOOR_TOKENS: u64 = 50_000;
const FLOOR_CALLS: u64 = 8;
const MOST_CALLS: u64 = 60;
const ACTIVE_SECS: u64 = 1800;
pub(crate) const ASKED: &str = "\n\nNo longer true, check again:";
const HOSTED: &str = "it only redoes by itself with a model on this computer; press r";

#[derive(Debug, PartialEq, Eq)]
pub enum Redo {
    Started(AgentId),
    Waiting(Timestamp),
    Blocked,
    Nothing,
}

impl Database {
    fn local_model(&self, run: RunId) -> Result<Option<ModelSettings>, StorageError> {
        let (workspace, agent): (String, String) = self.connection.query_row(
            "SELECT a.workspace_id, a.id FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id WHERE r.id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let model = super::learn::model_of(&self.connection, &workspace, &agent)?;
        Ok(model.filter(ModelSettings::is_local))
    }

    pub fn set_auto(&mut self, run: RunId, on: bool) -> Result<(), StorageError> {
        if on && self.run(run).is_ok() && self.local_model(run)?.is_none() {
            return Err(StorageError::rejected(ErrorKind::InvalidInput, HOSTED));
        }
        if on && !self.edits_of(run)?.is_empty() {
            let why = "it changed files, so it only runs again when you press r";
            return Err(StorageError::rejected(ErrorKind::InvalidInput, why));
        }
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE kept SET auto = ?2, blocked = NULL WHERE run_id = ?1",
                params![run.to_string(), on],
            )?;
            if changed == 0 {
                return Err(StorageError::rejected(
                    ErrorKind::InvalidInput,
                    "only a kept result can redo itself",
                ));
            }
            tx.event(EventKind::KeptChanged { run })?;
            Ok(())
        })
    }

    pub fn redo_due(&self) -> Result<Vec<RunId>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT run_id FROM kept WHERE auto = 1
             AND json_extract(verdict_json, '$.holding') = 'broken'",
        )?;
        let found = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        found.into_iter().map(parse_id).collect()
    }

    fn blocked(&mut self, run: RunId, reason: &str) -> Result<Redo, StorageError> {
        self.write(|tx| {
            let changed = tx.execute(
                "UPDATE kept SET blocked = ?2 WHERE run_id = ?1 AND blocked IS NOT ?2",
                params![run.to_string(), reason],
            )?;
            if changed > 0 {
                tx.event(EventKind::KeptChanged { run })?;
            }
            Ok(Redo::Blocked)
        })
    }

    pub fn redo(&mut self, run: RunId, request: RequestId) -> Result<Redo, StorageError> {
        if !self.redo_due()?.contains(&run) {
            return Ok(Redo::Nothing);
        }
        let view = self.run(run)?;
        let (workspace, agent): (String, String) = self.connection.query_row(
            "SELECT a.workspace_id, a.id FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id WHERE r.id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let workspace: WorkspaceId = parse_id(workspace)?;
        let question = view.input.split(ASKED).next().unwrap_or(&view.input);
        let same = "SELECT r.status, x.at FROM runs r JOIN sessions s ON s.id = r.session_id
             LEFT JOIN auto_redos x ON x.run_id = r.id
             WHERE s.agent_id = ?1 AND r.id != ?2
               AND substr(r.input, 1, instr(r.input || ?3, ?3) - 1) = ?4
             ORDER BY r.rowid DESC LIMIT 50";
        let earlier = self
            .connection
            .prepare_cached(same)?
            .query_map(params![agent, run.to_string(), ASKED, question], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, Option<i64>>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let unfinished = |status: &str| !matches!(status, "completed" | "failed" | "cancelled");
        if earlier.iter().any(|(status, _)| unfinished(status)) {
            return Ok(Redo::Nothing);
        }
        let Some(model) = self.local_model(run)? else {
            return self.blocked(run, HOSTED);
        };
        if earlier
            .first()
            .is_some_and(|(status, at)| at.is_some() && status != "completed")
        {
            return self.blocked(run, "the last redo did not finish; press r");
        }
        let since = SystemClock.now().0 - DAY_MS;
        let mut today: Vec<i64> = earlier
            .iter()
            .filter_map(|(_, at)| *at)
            .filter(|at| *at > since)
            .collect();
        today.sort_unstable();
        let (all, first): (u32, Option<i64>) = self.connection.query_row(
            "SELECT count(*), min(at) FROM auto_redos WHERE at > ?1",
            [since],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let freed = if today.len() >= EACH {
            today.first().copied()
        } else if all >= ALL {
            first
        } else {
            None
        };
        if let Some(at) = freed {
            self.blocked(run, "redone often today; it tries again tomorrow")?;
            return Ok(Redo::Waiting(Timestamp(at + DAY_MS)));
        }
        let used = self
            .objective(run)?
            .filter(|goal| goal.run == run)
            .map(|goal| goal.spent);
        let most = Preset::Standard.budget(&model).tokens;
        let budget = Budget {
            tokens: used
                .map_or(0, |spent| spent.tokens.saturating_mul(2))
                .clamp(FLOOR_TOKENS.min(most), most),
            calls: Some(
                used.map_or(0, |spent| spent.calls.saturating_mul(2))
                    .clamp(FLOOR_CALLS, MOST_CALLS),
            ),
            active_secs: ACTIVE_SECS,
            deadline: None,
            helpers: 2,
            review: false,
            grows: false,
            edits: false,
        };
        let broken: Vec<String> = self
            .verdict(run)?
            .into_iter()
            .flat_map(|view| view.items)
            .filter(|item| item.holding == protocol::Holding::Broken)
            .map(|item| item.text)
            .collect();
        let text = TaskText::try_from(format!("{question}{ASKED} {}", broken.join("; ")))
            .map_err(|_| StorageError::Value("redo text".to_owned()))?;
        let owner = self.agent(workspace, &view.agent)?;
        let agent = self.write(|tx| {
            let (next, agent) = submit_in(tx, &owner, &text, request, Some(&budget), None)?;
            tx.execute(
                "INSERT OR IGNORE INTO auto_redos VALUES (?1, ?2)",
                params![next.to_string(), tx.now().0],
            )?;
            tx.execute(
                "UPDATE kept SET blocked = NULL WHERE run_id = ?1",
                [run.to_string()],
            )?;
            tx.event(EventKind::KeptChanged { run })?;
            Ok(agent)
        })?;
        Ok(Redo::Started(agent))
    }
}
