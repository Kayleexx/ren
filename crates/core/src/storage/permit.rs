use super::{
    Database, Draft, DraftStep, Open, StorageError, draft, edits, parse_id, policy::permission_of,
};
use crate::tool::{CHANGED, Tool};
use protocol::{CheckResult, ErrorKind, OperationId, Permission, RunId, Support, state::RunState};
use rusqlite::params;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Permit(());

#[derive(Clone, Copy, Debug)]
pub(crate) enum Why {
    Asked { partial: bool },
    Automatic { run: RunId, bypass: bool },
    Undo,
}

#[cfg(test)]
impl Permit {
    pub(crate) fn for_tests() -> Self {
        Self(())
    }
}

const PARTIAL: &str = "SELECT EXISTS (
    WITH RECURSIVE tree (id) AS (SELECT (SELECT run_id FROM draft_runs WHERE draft_id = ?1
            ORDER BY rowid DESC LIMIT 1)
        UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
    SELECT 1 FROM tree CROSS JOIN runs r ON r.id = tree.id WHERE r.status IN (?2, ?3))";

impl Database {
    pub(crate) fn journal(
        &mut self,
        draft: &str,
        steps: &[DraftStep],
        why: Why,
    ) -> Result<Option<Permit>, StorageError> {
        match why {
            Why::Asked { partial: false } if self.partial(draft)? => {
                return Err(StorageError::rejected(
                    ErrorKind::InvalidInput,
                    "this task stopped part way; add --partial to apply unfinished work",
                ));
            }
            Why::Automatic { run, bypass } => {
                let safe = bypass
                    || self
                        .draft_files(draft)?
                        .iter()
                        .all(|file| file.risk.is_none() && file.content.is_some());
                if !safe
                    || self.clashed(draft)?
                    || self.partial(draft)?
                    || !self.applies_itself(run, bypass)?
                {
                    return Ok(None);
                }
            }
            Why::Asked { .. } | Why::Undo => {}
        }
        let (from, to) = match why {
            Why::Undo => ("applied", "undoing"),
            Why::Asked { .. } | Why::Automatic { .. } => ("open", "applying"),
        };
        self.write(|tx| {
            let moved = tx.execute(
                "UPDATE drafts SET state = ?3 WHERE id = ?1 AND state = ?2",
                params![draft, from, to],
            )?;
            if moved != 1 {
                return Ok(None);
            }
            tx.execute(
                "UPDATE draft_files SET step = NULL WHERE draft_id = ?1",
                [draft],
            )?;
            for step in steps {
                tx.execute(
                    "UPDATE draft_files SET was = ?3, put = ?4, step = 'pending'
                     WHERE draft_id = ?1 AND path = ?2",
                    params![draft, step.path, step.was, step.put],
                )?;
            }
            Ok(Some(Permit(())))
        })
    }

    fn clashed(&self, draft: &str) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM clashes WHERE draft_id = ?1)",
            [draft],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn partial(&self, draft: &str) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            PARTIAL,
            params![
                draft,
                RunState::Failed.as_str(),
                RunState::Cancelled.as_str()
            ],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn continued(&self, run: RunId) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT continues IS NOT NULL FROM runs WHERE id = ?1",
            [run.to_string()],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn applies_itself(
        &mut self,
        run: RunId,
        bypass: bool,
    ) -> Result<bool, StorageError> {
        let yours: bool = self.connection.query_row(
            "WITH RECURSIVE tree (id) AS (SELECT ?1
                 UNION ALL SELECT r.id FROM runs r JOIN tree u ON r.parent_run = u.id)
             SELECT EXISTS (SELECT 1 FROM tree CROSS JOIN tasks t ON t.run_id = tree.id
                 CROSS JOIN tool_operations o ON o.task_id = t.id
                 WHERE instr(o.outcome_json, ?2) > 0)",
            params![run.to_string(), CHANGED],
            |row| row.get(0),
        )?;
        let (agent, goal, continued): (String, Option<bool>, bool) = self.connection.query_row(
            "SELECT s.agent_id, (SELECT edits FROM objectives WHERE run_id = r.id),
                 r.continues IS NOT NULL
             FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let permission = permission_of(&self.connection, &agent, Tool::EditFiles.name())?;
        let allowed = (bypass && !continued)
            || (!yours && (permission == Permission::Allow || goal == Some(true)));
        if permission == Permission::Deny || !allowed {
            return Ok(false);
        }
        let check = self.run(run)?.check.map(|check| check.result);
        if goal.is_none() {
            return Ok(true);
        }
        if bypass {
            return Ok(check.is_none_or(|result| result == CheckResult::Passed)
                && self.write(|tx| super::objective::unmet(tx, run))?
                    != super::objective::PARTS_LEFT);
        }
        if check != Some(CheckResult::Passed) {
            return Ok(false);
        }
        let Some(view) = self.objective(run)? else {
            return Ok(false);
        };
        let mut items = view.requirements.iter().filter(|item| !item.removed);
        let first = items.next();
        Ok(first
            .into_iter()
            .chain(items)
            .all(|item| item.support == Some(Support::Checked))
            && first.is_some())
    }

    pub(crate) fn unfinished_drafts(&self) -> Result<Vec<(Draft, Permit)>, StorageError> {
        let mut statement = self
            .connection
            .prepare("SELECT id FROM drafts WHERE state IN ('applying', 'undoing')")?;
        let ids = statement
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        ids.iter()
            .map(|id| Ok((draft::read(&self.connection, id)?, Permit(()))))
            .collect()
    }

    pub(crate) fn start_undo(
        &mut self,
        operation: OperationId,
    ) -> Result<Option<Permit>, StorageError> {
        self.write(|tx| {
            let started = tx.execute(
                "UPDATE edits SET state = 'undoing' WHERE operation_id = ?1 AND state = 'written'",
                [operation.to_string()],
            )?;
            Ok((started == 1).then_some(Permit(())))
        })
    }

    pub(crate) fn open_edits(&self) -> Result<Vec<(Open, Permit)>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT e.*, r.config_json FROM edits e JOIN runs r ON r.id = e.run_id
             WHERE e.state IN ('writing', 'undoing') ORDER BY e.rowid",
        )?;
        let mut rows = statement.query([])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let open = Open {
                operation: parse_id(row.get("operation_id")?)?,
                root: edits::root_of(&row.get::<_, String>("config_json")?)?,
                change: edits::change(row)?,
                undoing: row.get::<_, String>("state")? == "undoing",
            };
            found.push((open, Permit(())));
        }
        Ok(found)
    }
}
