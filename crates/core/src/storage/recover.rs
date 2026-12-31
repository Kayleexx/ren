use super::{Database, Execution, StorageError, Tx};
use crate::model::{Message, Role};
use protocol::RunId;
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

const SAME: u32 = 3;
const ALL: u32 = 6;
const SHOWN: usize = 3;

pub(super) const REFUSED: &str = "o.outcome_json NOT LIKE '\"error: the user denied%'
    AND o.outcome_json NOT LIKE '\"error: not run:%'
    AND o.outcome_json NOT LIKE '\"error: this agent is not allowed%'
    AND o.outcome_json NOT LIKE '\"error: the agent that asked may not%'
    AND o.tool NOT IN ('progress', 'note_decision', 'remember')";

type Tries = BTreeMap<String, u32>;

fn tried(tx: &Tx<'_>, root: RunId) -> Result<Option<Tries>, StorageError> {
    let held: Option<Option<String>> = tx
        .query_row(
            "SELECT recovery FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    held.map(|json| {
        json.map_or(Ok(Tries::new()), |json| {
            serde_json::from_str(&json).map_err(StorageError::from)
        })
    })
    .transpose()
}

pub(super) fn set_aside(tx: &Tx<'_>, root: RunId) -> Result<Vec<String>, StorageError> {
    Ok(tried(tx, root)?
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, tries)| *tries >= SAME)
        .map(|(what, _)| what)
        .collect())
}

fn named(tool: &str, place: &str) -> String {
    match (tool, place) {
        (_, "") => format!("using {tool}"),
        ("edit_file", _) => format!("editing {place}"),
        ("create_file", _) => format!("creating {place}"),
        ("run_command", _) => format!("running `{place}`"),
        _ => format!("using {tool} on {place}"),
    }
}

struct Stuck {
    what: String,
    failed: Vec<String>,
}

fn stuck(tx: &Tx<'_>, execution: &Execution) -> Result<Stuck, StorageError> {
    let mut statement = tx.prepare(&format!(
        "SELECT o.tool,
             substr(coalesce(json_extract(o.arguments_json, '$.path'),
                 json_extract(o.arguments_json, '$.command'), ''), 1, 80),
             o.outcome_json
         FROM tool_operations o
         WHERE o.task_id = ?1 AND o.superseded = 0 AND o.folded = 0 AND o.status = 'failed'
             AND {REFUSED}
         ORDER BY o.rowid DESC LIMIT 20"
    ))?;
    let rows = statement
        .query_map([execution.task.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut counted = Tries::new();
    let mut failed: Vec<String> = Vec::new();
    for (tool, place, outcome) in rows {
        let what = named(&tool, &place);
        *counted.entry(what.clone()).or_default() += 1;
        let said = outcome
            .and_then(|json| serde_json::from_str::<String>(&json).ok())
            .unwrap_or_default();
        let first: String = said
            .lines()
            .next()
            .unwrap_or_default()
            .chars()
            .take(200)
            .collect();
        let line = format!("- {what}: {first}");
        if failed.len() < SHOWN && !failed.contains(&line) {
            failed.push(line);
        }
    }
    let what = counted
        .into_iter()
        .max_by_key(|(_, times)| *times)
        .map_or_else(|| "making progress".to_owned(), |(what, _)| what);
    Ok(Stuck { what, failed })
}

fn kept(tx: &Tx<'_>, run: RunId) -> Result<String, StorageError> {
    let mut statement = tx.prepare(
        "SELECT DISTINCT path FROM edits WHERE run_id = ?1 AND state != 'undone' ORDER BY path",
    )?;
    let paths = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(match paths.as_slice() {
        [] => "No files are changed yet.".to_owned(),
        paths => format!(
            "Your changes to {} are still there, so do not redo them.",
            paths.join(", ")
        ),
    })
}

fn note(reason: &str, stuck: &Stuck, tries: u32, kept: &str) -> String {
    let next = match tries {
        1 => "Start again from the request, reading what you need.".to_owned(),
        2 => "This is the second time. Do it a different way than before: for example write the \
              whole file with create_file instead of editing it, or use another tool or command."
            .to_owned(),
        _ => format!(
            "Leave this one out: {}. Do every other part of the request that does not depend on \
             it, then answer saying plainly what you left out and why.",
            stuck.what
        ),
    };
    let failed = match stuck.failed.as_slice() {
        [] => String::new(),
        failed => format!("What failed:\n{}\n", failed.join("\n")),
    };
    format!(
        "This message is from Ren, not from the user. You got stuck ({reason}).\n{failed}The \
         conversation so far is cleared so you get a fresh start. {kept}\n{next}"
    )
}

impl Database {
    pub(crate) fn unstick(
        &mut self,
        execution: &Execution,
        reason: &str,
    ) -> Result<Option<String>, StorageError> {
        self.write(|tx| {
            super::execution::owned(tx, execution)?;
            let run = execution.run;
            let root = super::budget::root_of(tx, run)?;
            let give_up = Some(reason.to_owned());
            if !super::finish::unfinished_children(tx, run)?.is_empty()
                || super::budget::reached(tx, run, 0)?.is_some()
            {
                return Ok(give_up);
            }
            let Some(mut tries) = tried(tx, root)? else {
                return Ok(give_up);
            };
            let stuck = stuck(tx, execution)?;
            let total: u32 = tries.values().sum();
            let most = if stuck.failed.is_empty() {
                SAME - 1
            } else {
                SAME
            };
            let times = tries.entry(stuck.what.clone()).or_default();
            if *times >= most || total >= ALL {
                return Ok(Some(format!(
                    "{reason}; still stuck {} after {total} fresh starts",
                    stuck.what
                )));
            }
            *times += 1;
            let times = *times;
            tx.execute(
                "UPDATE objectives SET recovery = ?2 WHERE run_id = ?1",
                params![root.to_string(), serde_json::to_string(&tries)?],
            )?;
            tx.execute(
                "UPDATE tool_operations SET folded = 1 WHERE task_id = ?1 AND superseded = 0",
                [execution.task.to_string()],
            )?;
            tx.execute(
                "UPDATE session_messages SET superseded = 1
                 WHERE session_id = ?1 AND run_id = ?2 AND role IN ('assistant', 'tool')",
                params![execution.session.to_string(), run.to_string()],
            )?;
            let told = note(reason, &stuck, times, &kept(tx, run)?);
            let message = Message {
                role: Role::User,
                content: told,
                tool_calls: Vec::new(),
                tool_call_id: None,
            };
            super::execution::append(tx, execution.session, run, &message, None)?;
            Ok(None)
        })
    }
}
