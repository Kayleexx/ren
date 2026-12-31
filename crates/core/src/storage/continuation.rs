use super::{
    Execution, Observed, StorageError, Tx,
    attach::{Attached, Step, attached},
    draft, edits, freshness, history, notice, parse_id,
    policy::{grant_key, permission_of},
};
use crate::tool::Tool;
use protocol::{Permission, RunId, state::RunState};
use rusqlite::params;

const MAX_CHAIN: usize = 8;
const MAX_CHANGED: usize = 20;
const STEP_TOKENS: usize = 400;
const MAX_REQUEST_CHARS: usize = 4000;
const COMMANDS: [&str; 6] = [
    "continue",
    "/continue",
    "resume",
    "keep going",
    "carry on",
    "go on",
];
const OPENINGS: [&str; 4] = [
    "/continue ",
    "continue the task",
    "continue the previous",
    "continue where",
];

#[derive(Debug)]
pub struct Report {
    pub step: Step,
    pub content: String,
    pub observed: Vec<Observed>,
}

#[derive(Debug)]
pub struct Unfinished {
    pub header: String,
    pub steps: Vec<Step>,
    pub reports: Vec<Report>,
}

fn asks_to_continue(input: &str) -> bool {
    let text = input.trim().to_lowercase();
    let bare = text.trim_end_matches(['.', '!']).trim_end();
    let bare = bare.strip_suffix(" please").unwrap_or(bare);
    let bare = bare.strip_prefix("please ").unwrap_or(bare);
    COMMANDS.contains(&bare) || OPENINGS.iter().any(|opening| bare.starts_with(opening))
}

struct Stopped {
    run: RunId,
    input: String,
    cancelled: bool,
    error: Option<String>,
}

fn chosen(tx: &Tx<'_>, run: RunId, agent: &str) -> Result<Vec<Stopped>, StorageError> {
    walk(tx, continued(tx, &run.to_string())?, agent)
}

fn continued(tx: &Tx<'_>, run: &str) -> Result<Option<String>, StorageError> {
    Ok(
        tx.query_row("SELECT continues FROM runs WHERE id = ?1", [run], |row| {
            row.get(0)
        })?,
    )
}

fn walk(tx: &Tx<'_>, mut next: Option<String>, agent: &str) -> Result<Vec<Stopped>, StorageError> {
    let mut found = Vec::new();
    while let Some(id) = next.take() {
        if found.len() >= MAX_CHAIN {
            break;
        }
        let (input, status, error, withheld, continues, missing): (
            String,
            String,
            Option<String>,
            bool,
            Option<String>,
            Option<String>,
        ) = tx.query_row(
            "SELECT input, status, error, withheld, continues,
                 (SELECT missing FROM objectives WHERE run_id = runs.id)
             FROM runs WHERE id = ?1",
            [&id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )?;
        let state = RunState::parse(&status).ok_or(StorageError::Value(status))?;
        let stopped: RunId = parse_id(id)?;
        let short = missing.filter(|parts| state == RunState::Completed && !parts.is_empty());
        if !(short.is_some() || matches!(state, RunState::Failed | RunState::Cancelled))
            || withheld
            || history::barred(tx, agent, stopped)?
        {
            break;
        }
        let again = asks_to_continue(&input);
        found.push(Stopped {
            run: stopped,
            input,
            cancelled: state == RunState::Cancelled,
            error: match short {
                Some(parts) => Some(format!(
                    "it answered with these parts not done: {}",
                    parts.lines().collect::<Vec<_>>().join("; ")
                )),
                None => error,
            },
        });
        if again {
            next = continues;
        }
    }
    Ok(found)
}

fn chain(tx: &Tx<'_>, execution: &Execution, agent: &str) -> Result<Vec<Stopped>, StorageError> {
    let explicit = chosen(tx, execution.run, agent)?;
    if !explicit.is_empty() {
        return Ok(explicit);
    }
    let current = execution.session.to_string();
    let mut statement = tx.prepare_cached(
        "SELECT id FROM sessions WHERE agent_id = ?1 AND delegated = 0
         ORDER BY id = ?2 DESC, opened DESC, rowid DESC LIMIT 2",
    )?;
    let sessions = statement
        .query_map([agent, &current], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    for session in sessions {
        let mut statement = tx.prepare_cached(
            "SELECT id, input, status, error, withheld FROM runs
             WHERE session_id = ?1 AND parent_run IS NULL
               AND rowid < (SELECT rowid FROM runs WHERE id = ?2)
             ORDER BY rowid DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(
                params![session, execution.run.to_string(), MAX_CHAIN as i64],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, bool>(4)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.is_empty() {
            continue;
        }
        let mut found = Vec::new();
        for (id, input, status, error, withheld) in rows {
            let state = RunState::parse(&status).ok_or(StorageError::Value(status))?;
            let unfinished = matches!(state, RunState::Failed | RunState::Cancelled);
            let run = parse_id(id)?;
            if !unfinished || withheld || history::barred(tx, agent, run)? {
                break;
            }
            let again = asks_to_continue(&input);
            found.push(Stopped {
                run,
                input,
                cancelled: state == RunState::Cancelled,
                error,
            });
            if !again {
                break;
            }
            let earlier = continued(tx, &run.to_string())?;
            if earlier.is_some() {
                found.extend(walk(tx, earlier, agent)?);
                break;
            }
        }
        return Ok(found);
    }
    Ok(Vec::new())
}

fn allowed(tx: &Tx<'_>, run: RunId, agent: &str, tool: &str) -> Result<bool, StorageError> {
    if permission_of(tx, agent, tool)? != Permission::Allow {
        return Ok(false);
    }
    notice::depend(tx, run, &grant_key(agent, tool))?;
    Ok(true)
}

fn steps_of(tx: &Tx<'_>, run: RunId) -> Result<Vec<Step>, StorageError> {
    let mut steps: Vec<Step> = attached(tx, run)?
        .iter()
        .filter_map(Attached::observed)
        .map(|(tool, arguments)| Step { tool, arguments })
        .collect();
    let mut statement = tx.prepare_cached(
        "SELECT o.tool, o.arguments_json FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.status = 'succeeded' AND o.superseded = 0
         ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([run.to_string()], |row| {
            Ok(Step {
                tool: row.get(0)?,
                arguments: row.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    steps.extend(rows);
    steps.retain(|step| freshness::FILE_TOOLS.contains(&step.tool.as_str()));
    Ok(steps)
}

fn reports_of(
    tx: &Tx<'_>,
    execution: &Execution,
    agent: &str,
    run: RunId,
) -> Result<Vec<Report>, StorageError> {
    let delegate = Tool::Delegate.name();
    if permission_of(tx, agent, delegate)? == Permission::Deny {
        return Ok(Vec::new());
    }
    notice::depend(tx, execution.run, &grant_key(agent, delegate))?;
    let mut statement = tx.prepare_cached(
        "SELECT c.id, a.name, c.input, coalesce(c.result, '') FROM runs c
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         WHERE c.parent_run = ?1 AND c.status = 'completed' AND c.withheld = 0
         ORDER BY c.rowid",
    )?;
    let rows = statement
        .query_map([run.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut reports = Vec::new();
    for (child, name, task, result) in rows {
        let id: RunId = parse_id(child.clone())?;
        if history::barred(tx, agent, id)? || !freshness::completed_holds(tx, id)? {
            continue;
        }
        reports.push(Report {
            step: Step {
                tool: Tool::Delegate.name().to_owned(),
                arguments: child,
            },
            content: format!("@{name} was asked: {task}\n@{name} reported: {result}"),
            observed: freshness::observed(tx, id)?,
        });
    }
    Ok(reports)
}

pub(super) fn unfinished(
    tx: &Tx<'_>,
    execution: &Execution,
    input: &str,
) -> Result<Option<Unfinished>, StorageError> {
    if !asks_to_continue(input) {
        return Ok(None);
    }
    let agent: String = tx.query_row(
        "SELECT agent_id FROM sessions WHERE id = ?1",
        [execution.session.to_string()],
        |row| row.get(0),
    )?;
    let chain = chain(tx, execution, &agent)?;
    let (Some(latest), Some(origin)) = (chain.first(), chain.last()) else {
        return Ok(None);
    };
    if let Some(held) = draft::open_of(tx, execution.run)? {
        draft::shown(tx, execution.run, &held)?;
    }
    let reason = match (&latest.error, latest.cancelled) {
        (_, true) => "the user stopped it",
        (Some(error), false) => error,
        (None, false) => "it failed",
    };
    let request: String = origin.input.chars().take(MAX_REQUEST_CHARS).collect();
    let mut header = format!(
        "The user asks you to continue your unfinished task.\n\
         The original request: {request}\n\
         Why it did not finish: {reason}.\n\
         Results of steps already taken follow; they were run again just now. Do not repeat \
         them. Do only what is still missing, then answer the original request. Nothing here \
         says which parts are done, so check the request against the results."
    );
    let mut changed = Vec::new();
    for stopped in chain.iter().rev() {
        for edit in edits::own(tx, stopped.run)? {
            if !changed.contains(&edit.path) {
                changed.push(edit.path);
            }
        }
    }
    if !changed.is_empty() {
        let more = changed.len().saturating_sub(MAX_CHANGED);
        changed.truncate(MAX_CHANGED);
        header.push_str("\nFiles you already changed for it: ");
        header.push_str(&changed.join(", "));
        if more > 0 {
            header.push_str(&format!(" and {more} more"));
        }
        header.push('.');
    }
    let mut steps: Vec<Step> = Vec::new();
    let mut reports = Vec::new();
    for stopped in chain.iter().rev() {
        for step in steps_of(tx, stopped.run)? {
            if !steps.contains(&step) && allowed(tx, execution.run, &agent, &step.tool)? {
                steps.push(step);
            }
        }
        reports.extend(reports_of(tx, execution, &agent, stopped.run)?);
    }
    let (context, output) = execution.config.model.token_limits();
    let room = (context.saturating_sub(output) as usize / 2 / STEP_TOKENS).max(1);
    let dropped = steps.len().saturating_sub(room);
    steps.drain(..dropped);
    if dropped > 0 {
        header.push_str(&format!(
            "\nThe {dropped} earliest reads are left out to fit; read them again if you need them."
        ));
    }
    Ok(Some(Unfinished {
        header,
        steps,
        reports,
    }))
}
