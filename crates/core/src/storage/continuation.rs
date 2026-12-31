use super::{
    Execution, Observed, StorageError, Tx,
    attach::{Attached, Step, attached},
    draft, edits, freshness, history, notice, parse_id,
    policy::{grant_key, permission_of},
};
use crate::tool::Tool;
use protocol::{Permission, RunId, state::RunState};
use rusqlite::{OptionalExtension, params};

const MAX_CHAIN: usize = 8;
const MAX_CHANGED: usize = 20;
const STEP_TOKENS: usize = 400;
const MAX_REQUEST_CHARS: usize = 4000;
const CHATS: u32 = 2;
const COMMANDS: [&str; 6] = [
    "continue",
    "/continue",
    "resume",
    "keep going",
    "carry on",
    "go on",
];
const OBJECTS: [&str; 9] = [
    "the task",
    "the previous task",
    "the goal",
    "the previous goal",
    "the work",
    "where you left off",
    "from where you left off",
    "where we left off",
    "where you stopped",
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
    COMMANDS.contains(&bare)
        || ["continue ", "resume "].iter().any(|verb| {
            bare.strip_prefix(verb)
                .is_some_and(|object| OBJECTS.contains(&object))
        })
}

struct Stopped {
    run: RunId,
    input: String,
    cancelled: bool,
    error: Option<String>,
}

fn before(tx: &Tx<'_>, run: &str, agent: &str, chats: u32) -> Result<Option<String>, StorageError> {
    let (known, current, helper): (Option<String>, String, bool) = tx.query_row(
        "SELECT coalesce(resumed, continues), session_id, parent_run IS NOT NULL
         FROM runs WHERE id = ?1",
        [run],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    if known.is_some() {
        return Ok(known);
    }
    if helper {
        return Ok(tx
            .query_row(
                "SELECT r.id FROM runs r JOIN sessions s ON s.id = r.session_id
                 WHERE s.agent_id = ?1 AND r.rowid < (SELECT rowid FROM runs WHERE id = ?2)
                     AND (r.parent_run IS NULL AND s.archived = 0 OR EXISTS
                         (SELECT 1 FROM runs p JOIN sessions a ON a.id = p.session_id
                          WHERE p.id = r.parent_run AND p.asked = 1 AND a.archived = 0))
                 ORDER BY r.rowid DESC LIMIT 1",
                [agent, run],
                |row| row.get(0),
            )
            .optional()?);
    }
    let mut statement = tx.prepare_cached(
        "SELECT id FROM sessions WHERE agent_id = ?1 AND delegated = 0 AND (archived = 0 OR id = ?2)
         ORDER BY id = ?2 DESC, opened DESC, rowid DESC LIMIT ?3",
    )?;
    let sessions = statement
        .query_map(params![agent, current, chats], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    for session in sessions {
        let found = tx
            .query_row(
                "SELECT id FROM runs
                 WHERE session_id = ?1 AND parent_run IS NULL
                   AND rowid < (SELECT rowid FROM runs WHERE id = ?2)
                 ORDER BY rowid DESC LIMIT 1",
                [session.as_str(), run],
                |row| row.get(0),
            )
            .optional()?;
        if found.is_some() {
            return Ok(found);
        }
    }
    Ok(None)
}

fn chain(tx: &Tx<'_>, execution: &Execution, agent: &str) -> Result<Vec<Stopped>, StorageError> {
    let mut found = Vec::new();
    let mut next = before(tx, &execution.run.to_string(), agent, CHATS)?;
    while let Some(id) = next.take() {
        if found.len() >= MAX_CHAIN {
            break;
        }
        let row = tx
            .query_row(
                "SELECT input, status, error, withheld,
                     (SELECT missing FROM objectives WHERE run_id = runs.id)
                 FROM runs WHERE id = ?1",
                [&id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, bool>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((input, status, error, withheld, missing)) = row else {
            break;
        };
        let state = RunState::parse(&status).ok_or(StorageError::Value(status))?;
        let stopped: RunId = parse_id(id.clone())?;
        let short = missing.filter(|parts| state == RunState::Completed && !parts.is_empty());
        if !(short.is_some() || matches!(state, RunState::Failed | RunState::Cancelled))
            || withheld
            || history::barred(tx, agent, stopped)?
        {
            break;
        }
        if asks_to_continue(&input) {
            next = before(tx, &id, agent, 1)?;
        }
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
    }
    Ok(found)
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

fn name(header: &mut String, what: &str, mut paths: Vec<String>) {
    if paths.is_empty() {
        return;
    }
    let more = paths.len().saturating_sub(MAX_CHANGED);
    paths.truncate(MAX_CHANGED);
    header.push_str(&format!("\n{what}: {}", paths.join(", ")));
    if more > 0 {
        header.push_str(&format!(" and {more} more"));
    }
    header.push('.');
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
    let run = execution.run.to_string();
    let picked = before(tx, &run, &agent, CHATS)?.unwrap_or_default();
    tx.execute(
        "UPDATE runs SET resumed = ?2 WHERE id = ?1",
        [&run, &picked],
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
    let total = origin.input.chars().count();
    let mut request = origin.input.clone();
    if total > MAX_REQUEST_CHARS {
        let tail = MAX_REQUEST_CHARS / 4;
        let start: String = origin
            .input
            .chars()
            .take(MAX_REQUEST_CHARS - tail)
            .collect();
        let end: String = origin.input.chars().skip(total - tail).collect();
        let cut = total - MAX_REQUEST_CHARS;
        request = format!("{start}\n[{cut} characters left out]\n{end}");
    }
    if asks_to_continue(&origin.input) {
        request = format!("not shown here. The oldest message this note reaches is \"{request}\"");
    }
    let mut header = format!(
        "The user asks you to continue your unfinished task.\n\
         The original request: {request}\n\
         Why it did not finish: {reason}."
    );
    let draft = draft::open_of(tx, execution.run)?;
    let (mut changed, mut waiting) = (Vec::new(), Vec::new());
    for stopped in chain.iter().rev() {
        for (path, seen) in edits::sighted(tx, stopped.run, draft.as_deref())? {
            let list = if seen { &mut changed } else { &mut waiting };
            if !list.contains(&path) {
                list.push(path);
            }
        }
    }
    name(&mut header, "Files you already changed for it", changed);
    name(
        &mut header,
        "Some of your changes to these files were never applied; they still wait for the user's \
         review in another chat, so check what the files hold now",
        waiting,
    );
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
    if !steps.is_empty() || !reports.is_empty() {
        header.push_str(
            "\nResults of steps already taken follow; they were run again just now. Do not \
             repeat them.",
        );
    }
    header.push_str(
        "\nDo only what is still missing, then answer the original request. Nothing here says \
         which parts are done, so check each part of the request yourself.",
    );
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
