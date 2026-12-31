use super::{
    Database, Execution, Limit, StorageError, Tx, budget,
    execution::{append, owned, run_status, set_task},
    finish::finish,
    parse_id,
};
use crate::{
    model::{Message, Role},
    tool::Delegation,
};
use protocol::{
    AgentId, AgentName, Budget, ErrorKind, EventKind, HelperView, ObjectiveAction, ObjectiveStop,
    ObjectiveView, OperationId, RequirementState, RequirementView, RunId, SessionId, Spent,
    Support, Timestamp,
    state::{RunState, TaskState, WaitReason},
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::collections::BTreeMap;

type Row = (
    String,
    u32,
    i64,
    Option<i64>,
    i64,
    Option<i64>,
    u32,
    Option<String>,
    bool,
    Option<String>,
    bool,
);

mod asked;
mod edits;
mod helpers;
mod requirements;
mod review;

pub(super) use asked::{ask_parts, missing, unasked};
pub(super) use helpers::{
    active_helpers, assigned, deliver, parked, reported, same_work, taken, undelivered, wake,
};
pub(crate) use requirements::{needle, unlabelled};
pub(super) use requirements::{outstanding, requirements, stated};
pub(super) use review::{neutral, review_pending};

const MAX_TEXT: usize = 300;
const LISTED_WHOLE: usize = 12;
const SETTLED_TEXT: usize = 60;
const RECENT_READS: u32 = 400;

const GROWTHS: u32 = 2;

const ALL_SHOWN: u8 = 0;
pub(super) const PARTS_LEFT: u8 = 1;
pub(super) const NOT_SHOWN: u8 = 2;

fn settled(tx: &Tx<'_>, root: RunId) -> Result<i64, StorageError> {
    Ok(requirements(tx, root)?
        .iter()
        .filter(|r| r.state == RequirementState::Done && !r.removed)
        .count() as i64)
}

pub(super) fn can_grow(tx: &Tx<'_>, root: RunId, limit: Limit) -> Result<bool, StorageError> {
    if !matches!(limit, Limit::Tokens | Limit::Calls) {
        return Ok(false);
    }
    let done = settled(tx, root)?;
    Ok(tx.query_row(
        "SELECT grows > 0 AND grown_done < ?2 FROM objectives WHERE run_id = ?1",
        params![root.to_string(), done],
        |row| row.get(0),
    )?)
}

pub(super) fn grow(tx: &Tx<'_>, root: RunId, limit: Limit) -> Result<bool, StorageError> {
    let column = match limit {
        Limit::Tokens => "tokens",
        Limit::Calls => "calls",
        _ => return Ok(false),
    };
    let done = settled(tx, root)?;
    let grown = tx.execute(
        &format!(
            "UPDATE objectives SET {column} = {column} * 2, grows = grows - 1, grown_done = ?2
             WHERE run_id = ?1 AND grows > 0 AND grown_done < ?2"
        ),
        params![root.to_string(), done],
    )?;
    Ok(grown > 0)
}

pub(super) fn create(
    tx: &Tx<'_>,
    run: RunId,
    goal: &str,
    budget: &Budget,
    big: bool,
) -> Result<(), StorageError> {
    budget
        .validate()
        .map_err(|reason| StorageError::rejected(ErrorKind::InvalidInput, reason))?;
    tx.execute(
        "INSERT INTO objectives (run_id, goal, tokens, calls, active_ms, deadline_at, helpers,
             created_at, review, grows, listed)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            run.to_string(),
            goal,
            budget.tokens as i64,
            budget.calls.map(|calls| calls as i64),
            (budget.active_secs * 1000) as i64,
            budget.deadline.map(|at| at.0),
            budget.helpers,
            tx.now().0,
            budget.review,
            if budget.grows { GROWTHS } else { 0 },
            big || enumerated(goal)
        ],
    )?;
    Ok(())
}

pub(super) fn continuable(
    tx: &Tx<'_>,
    stopped: RunId,
    agent: AgentId,
) -> Result<SessionId, StorageError> {
    let found: Option<(String, String, bool, Option<String>, String, bool)> = tx
        .query_row(
            "SELECT r.session_id, r.status, r.withheld, r.parent_run, s.agent_id,
                 coalesce((SELECT missing FROM objectives WHERE run_id = r.id), '') != ''
             FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [stopped.to_string()],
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
        )
        .optional()?;
    let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason.to_owned());
    let Some((session, status, withheld, parent, owner, missing)) = found else {
        return Err(StorageError::rejected(ErrorKind::NotFound, "no such task"));
    };
    if owner != agent.to_string() || parent.is_some() {
        return Err(refuse("only the agent that owns a task can continue it"));
    }
    let short = status == "completed" && missing;
    if !(short || matches!(status.as_str(), "failed" | "cancelled")) {
        return Err(refuse(
            "only a task that failed, was stopped or left parts undone can be continued",
        ));
    }
    if withheld || super::history::barred(tx, &owner, stopped)? {
        return Err(refuse("this task used something that is no longer allowed"));
    }
    parse_id(session)
}

pub(super) fn listed(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1 AND listed)",
        [root.to_string()],
        |row| row.get(0),
    )?)
}

pub(super) fn job(connection: &Connection, run: RunId) -> Result<bool, StorageError> {
    Ok(connection
        .query_row(
            "SELECT listed OR EXISTS (SELECT 1 FROM draft_runs x
                 JOIN draft_files f ON f.draft_id = x.draft_id WHERE x.run_id = ?1)
             FROM objectives WHERE run_id = ?1",
            [run.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

fn enumerated(request: &str) -> bool {
    request.lines().filter_map(asked::item).count() > 1
}

pub(super) fn coordinating(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(coordinator(tx, run)? && listed(tx, run)?)
}

pub(super) fn coordinator(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1)",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

pub(super) fn outdated(tx: &Tx<'_>, root: RunId, invocation: &str) -> Result<bool, StorageError> {
    Ok(asked_under(tx, invocation)?.is_some_and(|seen| seen < revision(tx, root).unwrap_or(seen)))
}

fn asked_under(tx: &Tx<'_>, invocation: &str) -> Result<Option<u32>, StorageError> {
    Ok(tx
        .prepare_cached(
            "SELECT revision FROM context_blocks WHERE invocation_id = ?1 AND kind = 'objective'",
        )?
        .query_row([invocation], |row| row.get(0))
        .optional()?)
}

pub(super) fn revision(tx: &Tx<'_>, root: RunId) -> Result<u32, StorageError> {
    Ok(tx.query_row(
        "SELECT revision FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?)
}

fn answered_last(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    Ok(tx
        .query_row(
            "SELECT tool_calls_json IS NULL FROM session_messages
             INDEXED BY session_messages_current
             WHERE run_id = ?1 AND role = 'assistant' AND superseded = 0 AND folded < 2
             ORDER BY seq DESC LIMIT 1",
            [root.to_string()],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(false))
}

const MAX_SAID_CHANGES: usize = 3;

pub(super) fn status(
    tx: &Tx<'_>,
    root: RunId,
) -> Result<(Option<String>, Vec<String>), StorageError> {
    let Some(view) = view(tx, root, false)? else {
        return Ok((None, Vec::new()));
    };
    let mut text = format!("Objective (revision {}): {}\n", view.revision, view.goal);
    if view.goal_revision > 1 {
        text.push_str("The user revised it; requirements recorded for an earlier revision may no longer apply.\n");
    }
    let removed: Vec<&str> = view
        .requirements
        .iter()
        .filter(|r| r.removed)
        .map(|r| r.id.as_str())
        .collect();
    if view.revision > 1 {
        let latest = view.history.len().saturating_sub(MAX_SAID_CHANGES);
        text.push_str(&format!(
            "The user changed it while you worked ({}). Redo only what the change affects and keep the rest. Write the answer from the requirements below as they read now, not from an earlier answer.\n",
            view.history[latest..].join("; ")
        ));
    }
    if !removed.is_empty() {
        text.push_str(&format!(
            "Removed by the user, leave out: {}\n",
            removed.join(", ")
        ));
    }
    if view.requirements.is_empty() {
        text.push_str(
            "No requirements recorded yet. Record them all in one `progress` call before working.\n",
        );
    } else {
        text.push_str("Requirements:\n");
        let settled = view
            .requirements
            .iter()
            .filter(|r| r.state != RequirementState::Pending && !r.removed)
            .count();
        let read = files_read(tx, root)?;
        let mut brief = Vec::new();
        let mut listed = 0;
        let mut unsettled = 0;
        for r in view.requirements.iter().filter(|r| !r.removed) {
            let known = r
                .text
                .split(|c: char| c.is_whitespace() || "`'\",;:()[]".contains(c))
                .map(|word| word.trim_end_matches('.'))
                .find_map(|word| read.get(word))
                .filter(|_| r.state == RequirementState::Pending)
                .map_or(String::new(), |call| {
                    unsettled += 1;
                    format!(", read in {call}")
                });
            let earlier = if r.revision < view.goal_revision {
                ", earlier revision"
            } else {
                ""
            };
            let support = match r.support {
                Some(Support::Claimed) => ", no evidence cited",
                Some(Support::Disputed) => ", refuted by the review",
                Some(_) => ", evidenced",
                None => "",
            };
            let doubtful = matches!(r.support, Some(Support::Claimed | Support::Disputed));
            if r.state == RequirementState::Done
                && settled > LISTED_WHOLE
                && !doubtful
                && earlier.is_empty()
            {
                let found = r.note.as_deref().unwrap_or(&r.text);
                let found: String = found.chars().take(SETTLED_TEXT).collect();
                brief.push(format!("{} {found}", r.id));
                continue;
            }
            listed += usize::from(r.state == RequirementState::Pending);
            let what = if listed <= LISTED_WHOLE {
                MAX_TEXT
            } else {
                SETTLED_TEXT
            };
            let note = r.note.as_deref().map_or(String::new(), |note| {
                format!(" ({})", note.chars().take(what).collect::<String>())
            });
            let waits = if r.waits.is_empty() {
                String::new()
            } else {
                format!(", waits for {}", r.waits.join(" "))
            };
            text.push_str(&format!(
                "- {} [{}{waits}{known}{support}{earlier}] {}{note}\n",
                r.id,
                r.state.as_str(),
                r.text.chars().take(what).collect::<String>()
            ));
        }
        if !brief.is_empty() {
            text.push_str(&format!("Done with evidence: {}\n", brief.join("; ")));
        }
        let pending = view.requirements.len() - removed.len() - settled;
        text.push_str(&format!("{settled} settled, {pending} pending."));
        if unsettled > 0 {
            text.push_str(
                " Those marked as read need no second look: settle them from what was found.",
            );
        }
        if pending > 1 {
            text.push_str(" Settle every one you have evidence for in the same `progress` call. Name the ids a helper takes on in `requirements`.");
        }
        text.push('\n');
    }
    if view.budget.review {
        text.push_str(
            "The user asked for an independent review: once every requirement is settled, ask \
             another agent with `delegate`, with 'Review:' as the task. Ren gives it the \
             statements and their sources but not your conclusions. Compare what it found with \
             yours; its report is advice to weigh, not proof.\n",
        );
    }
    let working: Vec<String> = view
        .helpers
        .iter()
        .filter(|h| !h.done)
        .map(|h| format!("@{}", h.agent))
        .collect();
    if !working.is_empty() {
        text.push_str(&format!(
            "Helpers still working: {}. Their reports arrive as messages. Do other useful work \
             meanwhile; if there is none, reply briefly without tools and you are woken when a \
             report arrives.\n",
            working.join(", ")
        ));
    }
    let open: Vec<&str> = view
        .requirements
        .iter()
        .filter(|r| r.state == RequirementState::Pending && !r.removed)
        .map(|r| r.id.as_str())
        .collect();
    if working.is_empty() && !open.is_empty() && answered_last(tx, root)? {
        text.push_str(&format!(
            "Your last reply was not accepted: {} {} still open. Do that work now and record it \
             with `progress` before answering again.\n",
            open.join(", "),
            if open.len() == 1 { "is" } else { "are" }
        ));
    }
    let calls = view.budget.calls.map_or(String::new(), |calls| {
        format!(", {} of {calls} model calls", view.spent.calls)
    });
    text.push_str(&format!(
        "Budget used: {} of {} tokens{calls}, {} of {} minutes.",
        view.spent.tokens,
        view.budget.tokens,
        view.spent.active_secs / 60,
        view.budget.active_secs / 60
    ));
    if view.spent.tokens / 4 >= view.budget.tokens / 5 {
        text.push_str(
            " Little is left: settle what you already have evidence for in one call, mark the \
             rest blocked, and answer.",
        );
    }
    let cited = view
        .requirements
        .into_iter()
        .flat_map(|r| r.evidence)
        .collect();
    Ok((Some(text), cited))
}

const FULL: &str = "this result is not checked for changes: 1,000 results are already kept, the \
    most Ren checks; stop keeping one, then keep this one";

fn view(tx: &Tx<'_>, root: RunId, detailed: bool) -> Result<Option<ObjectiveView>, StorageError> {
    let row: Option<Row> = tx
        .query_row(
            "SELECT goal, revision, tokens, calls, active_ms, deadline_at, helpers, stop, confirmed,
                 stop_detail, review FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                ))
            },
        )
        .optional()?;
    let Some((
        goal,
        revision,
        tokens,
        calls,
        active_ms,
        deadline,
        helpers,
        stop,
        confirmed,
        detail,
        review,
    )) = row
    else {
        return Ok(None);
    };
    let spent = budget::spent(tx, budget::Scope::Objective(root))?;
    let (cached, unreported): (i64, i64) = if !detailed {
        (0, 0)
    } else {
        tx.query_row(
            "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT coalesce(sum(json_extract(i.response_json, '$.usage.cached_input_tokens')), 0),
             coalesce(sum(i.status = 'completed' AND (
                 coalesce(json_extract(i.response_json, '$.usage.unreported'), 0)
                 OR coalesce(json_extract(i.response_json, '$.usage.input_tokens'), 0) = 0)), 0)
         FROM tree JOIN tasks t ON t.run_id = tree.id JOIN attempts a ON a.task_id = t.id
         JOIN model_invocations i ON i.attempt_id = a.id",
            [root.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?
    };
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT r.id, a.name, r.input, r.status IN ('completed', 'failed', 'cancelled')
         FROM tree JOIN runs r ON r.id = tree.id JOIN sessions s ON s.id = r.session_id
         JOIN agents a ON a.id = s.agent_id WHERE r.id != ?1 ORDER BY r.rowid",
    )?;
    let helpers_view = statement
        .query_map([root.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .map(|(run, agent, task, done)| {
            Ok(HelperView {
                run: parse_id(run)?,
                agent: AgentName::try_from(agent.clone())
                    .map_err(|_| StorageError::Value(agent))?,
                task: task.chars().take(MAX_TEXT).collect(),
                done,
            })
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    let mut requirements = requirements(tx, root)?;
    if review {
        review::apply(tx, root, &mut requirements)?;
    }
    let history = edits::edits(tx, root)?;
    let detail = match stop {
        Some(_) => detail,
        None if detailed && super::kept::left_out(tx, root)? => Some(FULL.to_owned()),
        None => None,
    };
    let secs = |ms: i64| ms.max(0).unsigned_abs() / 1000;
    let grows = tx.query_row(
        "SELECT grows > 0 FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?;
    Ok(Some(ObjectiveView {
        run: root,
        goal,
        revision,
        goal_revision: edits::goal_revision(&history),
        history: history
            .iter()
            .filter(|edit| !edit.is_asked())
            .map(edits::described)
            .collect(),
        budget: Budget {
            tokens: tokens.unsigned_abs(),
            calls: calls.map(i64::unsigned_abs),
            active_secs: secs(active_ms),
            deadline: deadline.map(Timestamp),
            helpers,
            review,
            grows,
        },
        spent: Spent {
            tokens: spent.tokens,
            uncertain_tokens: spent.uncertain_tokens,
            cached_tokens: cached.unsigned_abs(),
            unreported_calls: unreported.unsigned_abs(),
            calls: spent.calls,
            active_secs: secs(spent.active_ms),
            worker_secs: secs(spent.worker_ms),
            wall_secs: secs(spent.wall_ms),
        },
        stop: stop.as_deref().and_then(ObjectiveStop::parse),
        stop_detail: detail,
        requirements,
        helpers: helpers_view,
        confirmed,
        models: Vec::new(),
        review: review
            .then(|| review::review_report(tx, root))
            .transpose()?
            .flatten(),
    }))
}

pub(super) fn unmet(tx: &Tx<'_>, root: RunId) -> Result<u8, StorageError> {
    let Some(view) = view(tx, root, false)? else {
        return Ok(ALL_SHOWN);
    };
    let left = view
        .requirements
        .iter()
        .any(|r| !r.removed && !r.state.finished());
    Ok(match view.shortfall() {
        Some(_) if left => PARTS_LEFT,
        Some(_) => NOT_SHOWN,
        None => ALL_SHOWN,
    })
}

fn files_read(tx: &Tx<'_>, root: RunId) -> Result<BTreeMap<String, String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT json_extract(o.arguments_json, '$.path'), o.call_id
         FROM tool_operations o INDEXED BY tool_operations_reads
         WHERE o.task_id = (SELECT id FROM tasks WHERE run_id = ?1) AND o.tool = 'read_file'
           AND o.status = 'succeeded' AND o.superseded = 0
         ORDER BY o.rowid DESC LIMIT ?2",
    )?;
    let rows = statement.query_map(params![root.to_string(), RECENT_READS], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get(1)?))
    })?;
    let mut found = BTreeMap::new();
    for row in rows {
        if let (Some(path), call) = row? {
            found.entry(path).or_insert(call);
        }
    }
    Ok(found)
}

fn forget_stall(tx: &Tx<'_>, root: RunId) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE objectives SET resumed = (SELECT coalesce(max(m.seq), 0) FROM session_messages m
             JOIN runs r ON r.session_id = m.session_id WHERE r.id = ?1) WHERE run_id = ?1",
        [root.to_string()],
    )?;
    Ok(())
}

impl Database {
    pub fn models_of(
        &self,
        run: RunId,
    ) -> Result<Vec<(protocol::ModelSettings, u64, u64)>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "WITH RECURSIVE tree (id) AS (SELECT ?1
                 UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
             SELECT json_extract(r.config_json, '$.model'), sum(coalesce(i.reserved, 0)),
                 count(i.id) FILTER (WHERE i.status != 'failed' OR i.reserved > 0)
             FROM tree JOIN runs r ON r.id = tree.id JOIN tasks t ON t.run_id = r.id
             LEFT JOIN attempts a ON a.task_id = t.id
             LEFT JOIN model_invocations i ON i.attempt_id = a.id
             WHERE r.config_json IS NOT NULL GROUP BY 1 ORDER BY min(r.rowid)",
        )?;
        let rows = statement.query_map([run.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
        })?;
        let mut found: Vec<(protocol::ModelSettings, u64, u64)> = Vec::new();
        for row in rows {
            let (json, tokens, calls): (String, i64, i64) = row?;
            let model = serde_json::from_str(&json)?;
            found.push((model, tokens.unsigned_abs(), calls.unsigned_abs()));
        }
        let mut helpers = self.connection.prepare_cached(
            "SELECT json_extract(c.config_json, '$.model') FROM agents a
             JOIN agent_config_versions c ON c.agent_id = a.id AND c.version =
                 (SELECT max(version) FROM agent_config_versions WHERE agent_id = a.id)
             WHERE json_type(c.config_json, '$.model') = 'object' AND a.status != 'disabled'
               AND a.workspace_id = (SELECT o.workspace_id FROM runs r
                   JOIN sessions s ON s.id = r.session_id JOIN agents o ON o.id = s.agent_id
                   WHERE r.id = ?1)",
        )?;
        let main = found.first().map(|(model, ..)| model.place());
        for json in helpers.query_map([run.to_string()], |row| row.get::<_, String>(0))? {
            let own: protocol::OwnModel = serde_json::from_str(&json?)?;
            let reachable = own.takes_outside_work || Some(own.settings.place()) == main;
            if reachable && !found.iter().any(|(known, ..)| *known == own.settings) {
                found.push((own.settings, 0, 0));
            }
        }
        Ok(found)
    }

    pub fn model_of(&self, run: RunId) -> Result<Option<protocol::ModelSettings>, StorageError> {
        let config: Option<String> = self.connection.query_row(
            "SELECT config_json FROM runs WHERE id = ?1",
            [run.to_string()],
            |row| row.get(0),
        )?;
        Ok(config
            .and_then(|json| serde_json::from_str::<super::RunConfig>(&json).ok())
            .map(|config| config.model))
    }

    pub fn continue_run(
        &mut self,
        stopped: RunId,
        request: protocol::RequestId,
    ) -> Result<(RunId, AgentId), StorageError> {
        let (workspace, agent): (String, String) = self
            .connection
            .query_row(
                "SELECT a.workspace_id, a.name FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id WHERE r.id = ?1",
                [stopped.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .ok_or_else(|| StorageError::rejected(ErrorKind::NotFound, "no such task"))?;
        let agent = AgentName::try_from(agent.clone()).map_err(|_| StorageError::Value(agent))?;
        let text = protocol::TaskText::try_from("continue".to_owned())
            .map_err(|_| StorageError::Value("continue".to_owned()))?;
        self.submit_with(
            parse_id(workspace)?,
            &agent,
            &text,
            request,
            None,
            Some(stopped),
        )
    }

    pub fn has_parts(&mut self, run: RunId) -> Result<bool, StorageError> {
        self.write(|tx| listed(tx, budget::root_of(tx, run)?))
    }

    pub fn objective(&mut self, run: RunId) -> Result<Option<ObjectiveView>, StorageError> {
        self.write(|tx| {
            let root = budget::root_of(tx, run)?;
            view(tx, root, true)
        })
    }

    pub fn change_objective(
        &mut self,
        run: RunId,
        action: &ObjectiveAction,
    ) -> Result<ObjectiveView, StorageError> {
        self.write(|tx| {
            let root = budget::root_of(tx, run)?;
            if !coordinator(tx, root)? {
                return Err(StorageError::rejected(ErrorKind::NotFound, "this task is not a goal"));
            }
            let finished = super::is_terminal(run_status(tx, root)?);
            let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason.to_owned());
            let id = root.to_string();
            match action {
                ObjectiveAction::Confirm if finished => {
                    tx.execute("UPDATE objectives SET confirmed = 1 WHERE run_id = ?1", [&id])?;
                }
                ObjectiveAction::Confirm => return Err(refuse("a goal can be confirmed once it is finished")),
                _ if finished => return Err(refuse("this goal has already finished")),
                ObjectiveAction::Pause => {
                    tx.execute("UPDATE objectives SET stop = 'paused' WHERE run_id = ?1", [&id])?;
                }
                ObjectiveAction::Resume => {
                    tx.execute(
                        "UPDATE objectives SET stop = NULL, stop_detail = NULL WHERE run_id = ?1",
                        [&id],
                    )?;
                    forget_stall(tx, root)?;
                }
                ObjectiveAction::Raise { budget } => {
                    budget.validate().map_err(&refuse)?;
                    tx.execute(
                        "UPDATE objectives SET tokens = max(tokens, ?2),
                             calls = CASE WHEN ?3 IS NULL THEN NULL ELSE max(coalesce(calls, 0), ?3) END,
                             active_ms = max(active_ms, ?4), deadline_at = ?5, helpers = ?6,
                             stop = CASE WHEN stop IN ('budget', 'deadline') THEN NULL ELSE stop END
                         WHERE run_id = ?1",
                        params![
                            id,
                            budget.tokens as i64,
                            budget.calls.map(|calls| calls as i64),
                            (budget.active_secs * 1000) as i64,
                            budget.deadline.map(|at| at.0),
                            budget.helpers
                        ],
                    )?;
                }
                ObjectiveAction::Revise { .. }
                | ObjectiveAction::Tie { .. }
                | ObjectiveAction::Add { .. }
                | ObjectiveAction::Reword { .. }
                | ObjectiveAction::Remove { .. } => {
                    edits::edit(tx, root, action)?;
                }
            }
            if !finished {
                for parked in parked(tx, root)? {
                    wake(tx, parked)?;
                }
            }
            tx.event(EventKind::RunWaiting { run: root })?;
            view(tx, root, true)?.ok_or(StorageError::Superseded)
        })
    }
}
