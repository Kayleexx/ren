use super::{
    Database, Execution, StorageError, Tx, budget,
    execution::{append, owned, run_status, set_task},
    finish::finish,
    parse_id,
};
use crate::model::{Message, Role};
use protocol::{
    AgentId, AgentName, Budget, ErrorKind, EventKind, HelperView, ObjectiveAction, ObjectiveStop,
    ObjectiveView, OperationId, RequirementState, RequirementView, RunId, SessionId, Spent,
    Support, Timestamp,
    state::{RunState, TaskState, WaitReason},
};
use rusqlite::{OptionalExtension, params};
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
);

const MAX_REQUIREMENTS: usize = 40;
const MAX_TEXT: usize = 300;
const MAX_REPORT: usize = 32 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    path: String,
    contains: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    id: String,
    text: Option<String>,
    state: String,
    #[serde(default)]
    evidence: Vec<String>,
    note: Option<String>,
    check: Option<Check>,
}

pub(super) fn create(
    tx: &Tx<'_>,
    run: RunId,
    goal: &str,
    budget: &Budget,
) -> Result<(), StorageError> {
    budget
        .validate()
        .map_err(|reason| StorageError::rejected(ErrorKind::InvalidInput, reason))?;
    tx.execute(
        "INSERT INTO objectives (run_id, goal, tokens, calls, active_ms, deadline_at, helpers,
             created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            run.to_string(),
            goal,
            budget.tokens as i64,
            budget.calls.map(|calls| calls as i64),
            (budget.active_secs * 1000) as i64,
            budget.deadline.map(|at| at.0),
            budget.helpers,
            tx.now().0
        ],
    )?;
    Ok(())
}

pub(super) fn continuable(
    tx: &Tx<'_>,
    stopped: RunId,
    agent: AgentId,
) -> Result<SessionId, StorageError> {
    let found: Option<(String, String, bool, Option<String>, String)> = tx
        .query_row(
            "SELECT r.session_id, r.status, r.withheld, r.parent_run, s.agent_id
             FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [stopped.to_string()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()?;
    let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason.to_owned());
    let Some((session, status, withheld, parent, owner)) = found else {
        return Err(StorageError::rejected(ErrorKind::NotFound, "no such task"));
    };
    if owner != agent.to_string() || parent.is_some() {
        return Err(refuse("only the agent that owns a task can continue it"));
    }
    if !matches!(status.as_str(), "failed" | "cancelled") {
        return Err(refuse(
            "only a task that failed or was stopped can be continued",
        ));
    }
    if withheld || super::history::barred(tx, &owner, stopped)? {
        return Err(refuse("this task used something that is no longer allowed"));
    }
    parse_id(session)
}

pub(super) fn coordinator(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1)",
        [run.to_string()],
        |row| row.get(0),
    )?)
}

fn revision(tx: &Tx<'_>, root: RunId) -> Result<u32, StorageError> {
    Ok(tx.query_row(
        "SELECT revision FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| row.get(0),
    )?)
}

fn recorded(outcome: &str) -> Option<u32> {
    outcome
        .rsplit_once("(revision ")?
        .1
        .trim_end_matches([')', '"'])
        .parse()
        .ok()
}

fn cited(tx: &Tx<'_>, root: RunId, call: &str) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT EXISTS (
             SELECT 1 FROM tree JOIN tasks t ON t.run_id = tree.id
             JOIN tool_operations o ON o.task_id = t.id
             WHERE o.call_id = ?2 AND o.status = 'succeeded' AND o.superseded = 0
               AND o.tool NOT IN ('progress', 'stop_helper')
               AND (o.tool != 'delegate' OR NOT EXISTS (
                   SELECT 1 FROM runs c WHERE c.parent_operation = o.id
                   AND (c.status != 'completed' OR c.outdated = 1))))",
        params![root.to_string(), call],
        |row| row.get(0),
    )?)
}

pub(super) fn requirements(tx: &Tx<'_>, root: RunId) -> Result<Vec<RequirementView>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT o.arguments_json, coalesce(o.outcome_json, '') FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
           AND o.superseded = 0 ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([root.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut order = Vec::new();
    let mut found: BTreeMap<String, RequirementView> = BTreeMap::new();
    for (arguments, outcome) in rows {
        let Ok(update) = serde_json::from_str::<Progress>(&arguments) else {
            continue;
        };
        let Some(state) = RequirementState::parse(&update.state) else {
            continue;
        };
        let entry = found.entry(update.id.clone()).or_insert_with(|| {
            order.push(update.id.clone());
            RequirementView {
                id: update.id.clone(),
                text: String::new(),
                state,
                support: None,
                evidence: Vec::new(),
                note: None,
                revision: 1,
                check: None,
            }
        });
        if let Some(text) = update.text {
            entry.text = text;
        }
        entry.state = state;
        if !update.evidence.is_empty() || state != RequirementState::Done {
            entry.evidence = update.evidence;
        }
        entry.note = update.note;
        if let Some(check) = update.check {
            entry.check = Some(format!("{} contains {:?}", check.path, check.contains));
        }
        entry.revision = recorded(&outcome).unwrap_or(entry.revision);
    }
    let checks: BTreeMap<String, bool> = tx
        .query_row(
            "SELECT checks FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )?
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    let completed = run_status(tx, root)? == RunState::Completed;
    let mut views = Vec::new();
    for id in order {
        let Some(mut view) = found.remove(&id) else {
            continue;
        };
        if view.state == RequirementState::Done {
            let mut support = Support::Claimed;
            if !view.evidence.is_empty() {
                let mut all = true;
                for call in &view.evidence {
                    all &= cited(tx, root, call)?;
                }
                if all {
                    support = if completed {
                        Support::Current
                    } else {
                        Support::Evidenced
                    };
                }
            }
            match checks.get(&view.id) {
                Some(true) => support = Support::Checked,
                Some(false) => view.note = Some("Ren's check of this did not pass".to_owned()),
                None => {}
            }
            view.support = Some(support);
        }
        views.push(view);
    }
    Ok(views)
}

pub(super) fn status(tx: &Tx<'_>, root: RunId) -> Result<Option<String>, StorageError> {
    let Some(view) = view(tx, root)? else {
        return Ok(None);
    };
    let mut text = format!("Objective (revision {}): {}\n", view.revision, view.goal);
    if view.revision > 1 {
        text.push_str("The user revised it; requirements recorded for an earlier revision may no longer apply.\n");
    }
    if view.requirements.is_empty() {
        text.push_str(
            "No requirements recorded yet. Record them with `progress` before working.\n",
        );
    } else {
        text.push_str("Requirements:\n");
        for r in &view.requirements {
            let earlier = if r.revision < view.revision {
                ", earlier revision"
            } else {
                ""
            };
            let cited = if r.evidence.is_empty() {
                String::new()
            } else {
                format!(", evidence {}", r.evidence.join(" "))
            };
            let note = r
                .note
                .as_deref()
                .map_or(String::new(), |note| format!(" ({note})"));
            text.push_str(&format!(
                "- {} [{}{cited}{earlier}] {}{note}\n",
                r.id,
                r.state.as_str(),
                r.text
            ));
        }
    }
    let working: Vec<String> = view
        .helpers
        .iter()
        .filter(|h| !h.done)
        .map(|h| format!("@{}", h.agent))
        .collect();
    if !working.is_empty() {
        text.push_str(&format!(
            "Helpers still working: {}. Their reports arrive as messages; you need not wait idle.\n",
            working.join(", ")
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
    Ok(Some(text))
}

fn view(tx: &Tx<'_>, root: RunId) -> Result<Option<ObjectiveView>, StorageError> {
    let row: Option<Row> = tx
        .query_row(
            "SELECT goal, revision, tokens, calls, active_ms, deadline_at, helpers, stop, confirmed,
                 stop_detail FROM objectives WHERE run_id = ?1",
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
    )) = row
    else {
        return Ok(None);
    };
    let spent = budget::spent(tx, budget::Scope::Objective(root))?;
    let (cached, unreported): (i64, i64) = tx.query_row(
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
    )?;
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
    let secs = |ms: i64| ms.max(0).unsigned_abs() / 1000;
    Ok(Some(ObjectiveView {
        run: root,
        goal,
        revision,
        budget: Budget {
            tokens: tokens.unsigned_abs(),
            calls: calls.map(i64::unsigned_abs),
            active_secs: secs(active_ms),
            deadline: deadline.map(Timestamp),
            helpers,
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
        stop_detail: detail.filter(|_| stop.is_some()),
        requirements: requirements(tx, root)?,
        helpers: helpers_view,
        confirmed,
    }))
}

pub(super) fn outstanding(tx: &Tx<'_>, root: RunId) -> Result<bool, StorageError> {
    let current = revision(tx, root)?;
    Ok(requirements(tx, root)?.iter().any(|r| {
        r.revision == current
            && (r.state == RequirementState::Pending
                || (r.state == RequirementState::Done
                    && r.check.is_some()
                    && r.support != Some(Support::Checked)))
    }))
}

pub(super) fn active_helpers(tx: &Tx<'_>, root: RunId) -> Result<(u32, u32), StorageError> {
    Ok(tx.query_row(
        "SELECT (SELECT count(*) FROM runs WHERE parent_run = ?1
                 AND status IN ('queued', 'running', 'waiting')),
                helpers FROM objectives WHERE run_id = ?1",
        [root.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}

pub(super) fn assigned(agent: &AgentName, call: &str) -> String {
    format!(
        "assigned to @{agent}; its report arrives as a message when it is done (cite it as {call}). \
         Carry on with other work meanwhile."
    )
}

pub(super) fn deliver(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.id, a.name, c.status, coalesce(c.result, c.error, ''), o.call_id FROM runs c
         JOIN tool_operations o ON o.id = c.parent_operation
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         WHERE c.parent_run = ?1 AND o.status = 'succeeded' AND o.superseded = 0
           AND c.status IN ('completed', 'failed', 'cancelled')
           AND (c.delivered = 0 OR EXISTS (SELECT 1 FROM session_messages m
               WHERE m.session_id = ?2 AND m.seq = c.delivered AND m.superseded = 1))
         ORDER BY c.rowid",
    )?;
    let finished = statement
        .query_map(
            params![execution.run.to_string(), execution.session.to_string()],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for (child, agent, status, mut text, call) in finished {
        super::runs::truncate(&mut text, MAX_REPORT);
        let body = match status.as_str() {
            "completed" => format!("Report from @{agent} (cite it as {call}):\n{text}"),
            _ => format!("@{agent} did not finish the work assigned in {call}: {text}"),
        };
        append(
            tx,
            execution.session,
            execution.run,
            &Message::new(Role::User, body),
            None,
        )?;
        let seq: i64 = tx.query_row(
            "SELECT max(seq) FROM session_messages WHERE session_id = ?1",
            [execution.session.to_string()],
            |row| row.get(0),
        )?;
        tx.execute(
            "UPDATE runs SET delivered = ?2 WHERE id = ?1",
            params![child, seq],
        )?;
    }
    Ok(())
}

pub(super) fn wake(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    if run_status(tx, run)? != RunState::Waiting || budget::stopped(tx, run)?.is_some() {
        return Ok(());
    }
    let asked: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM approvals WHERE run_id = ?1 AND status = 'pending')",
        [run.to_string()],
        |row| row.get(0),
    )?;
    if asked {
        return Ok(());
    }
    let task: String = tx.query_row(
        "SELECT id FROM tasks WHERE run_id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    set_task(tx, parse_id(task)?, TaskState::Ready)?;
    let running = RunState::Waiting.transition(RunState::Running)?;
    tx.execute(
        "UPDATE runs SET status = ?2 WHERE id = ?1",
        params![run.to_string(), running.as_str()],
    )?;
    tx.event(EventKind::RunStarted { run })?;
    Ok(())
}

fn parked(tx: &Tx<'_>, root: RunId) -> Result<Vec<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id) AS (SELECT ?1
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT r.id FROM tree JOIN runs r ON r.id = tree.id JOIN tasks t ON t.run_id = r.id
         WHERE r.status = 'waiting' AND t.wait_reason = ?2 ORDER BY r.rowid DESC",
    )?;
    statement
        .query_map(
            params![root.to_string(), WaitReason::Input.as_str()],
            |row| row.get::<_, String>(0),
        )?
        .map(|id| parse_id(id?))
        .collect()
}

fn words(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn reusable(
    tx: &Tx<'_>,
    root: RunId,
    agent: &str,
    task: &str,
) -> Result<Option<RunId>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT c.id, c.input, c.config_json FROM runs c
         JOIN sessions s ON s.id = c.session_id JOIN agents a ON a.id = s.agent_id
         JOIN objectives o ON o.run_id = c.parent_run
         WHERE c.parent_run = ?1 AND lower(a.name) = lower(?2) AND c.status = 'completed'
           AND c.outdated = 0 AND c.withheld = 0
           AND c.created_at >= coalesce(o.revised_at, 0)
         ORDER BY c.rowid DESC",
    )?;
    let candidates = statement
        .query_map(params![root.to_string(), agent], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let wanted = words(task);
    for (child, input, config) in candidates {
        if words(&input) != wanted {
            continue;
        }
        let child: RunId = parse_id(child)?;
        let pinned = config
            .and_then(|json| serde_json::from_str::<serde_json::Value>(&json).ok())
            .and_then(|config| config["agent_config_version"].as_u64());
        let current: i64 = tx.query_row(
            "SELECT max(c.version) FROM agent_config_versions c JOIN agents a ON a.id = c.agent_id
             WHERE lower(a.name) = lower(?1) AND a.workspace_id = (SELECT a2.workspace_id
                 FROM runs r JOIN sessions s ON s.id = r.session_id JOIN agents a2 ON a2.id = s.agent_id
                 WHERE r.id = ?2)",
            params![agent, root.to_string()],
            |row| row.get(0),
        )?;
        let owner: String = tx.query_row(
            "SELECT s.agent_id FROM runs r JOIN sessions s ON s.id = r.session_id WHERE r.id = ?1",
            [root.to_string()],
            |row| row.get(0),
        )?;
        if pinned == Some(current.unsigned_abs())
            && !super::history::barred(tx, &owner, child)?
            && super::freshness::completed_holds(tx, child)?
        {
            return Ok(Some(child));
        }
    }
    Ok(None)
}

impl Database {
    pub fn reusable_report(
        &mut self,
        execution: &Execution,
        agent: &str,
        task: &str,
    ) -> Result<Option<(RunId, Vec<super::Observed>)>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if !coordinator(tx, execution.run)? {
                return Ok(None);
            }
            match reusable(tx, execution.run, agent, task)? {
                None => Ok(None),
                Some(child) => Ok(Some((child, super::freshness::observed(tx, child)?))),
            }
        })
    }

    pub fn reuse_report(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        child: RunId,
        agent: &str,
        task: &str,
    ) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if reusable(tx, execution.run, agent, task)? != Some(child) {
                return Ok(false);
            }
            let (name, mut result): (String, String) = tx.query_row(
                "SELECT a.name, coalesce(c.result, '') FROM runs c JOIN sessions s ON s.id = c.session_id
                 JOIN agents a ON a.id = s.agent_id WHERE c.id = ?1",
                [child.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            super::runs::truncate(&mut result, MAX_REPORT);
            let output = format!(
                "Report from @{name}, reused: it already did this for this objective and nothing \
                 it relied on has changed (cite it as {call}):\n{result}"
            );
            let session = execution.session.to_string();
            super::finish::answer_call(tx, execution.run, &session, &operation.to_string(), call, true, &output)?;
            Ok(true)
        })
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

    pub fn objective(&mut self, run: RunId) -> Result<Option<ObjectiveView>, StorageError> {
        self.write(|tx| {
            let root = budget::root_of(tx, run)?;
            view(tx, root)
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
                return Err(StorageError::rejected(ErrorKind::NotFound, "this task is not an objective"));
            }
            let finished = super::is_terminal(run_status(tx, root)?);
            let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason.to_owned());
            let id = root.to_string();
            match action {
                ObjectiveAction::Confirm if finished => {
                    tx.execute("UPDATE objectives SET confirmed = 1 WHERE run_id = ?1", [&id])?;
                }
                ObjectiveAction::Confirm => return Err(refuse("an objective can be confirmed once it is finished")),
                _ if finished => return Err(refuse("this objective has already finished")),
                ObjectiveAction::Pause => {
                    tx.execute("UPDATE objectives SET stop = 'paused' WHERE run_id = ?1", [&id])?;
                }
                ObjectiveAction::Resume => {
                    tx.execute(
                        "UPDATE objectives SET stop = NULL, stop_detail = NULL WHERE run_id = ?1",
                        [&id],
                    )?;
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
                ObjectiveAction::Revise { goal } => {
                    let goal = goal.trim();
                    if goal.is_empty() || goal.len() > protocol::MAX_TASK_BYTES {
                        return Err(refuse("the goal is empty or too long"));
                    }
                    tx.execute(
                        "UPDATE objectives SET revision = revision + 1, goal = ?2, revised_at = ?3,
                             stop = CASE WHEN stop = 'stalled' THEN NULL ELSE stop END
                         WHERE run_id = ?1",
                        params![id, goal, tx.now().0],
                    )?;
                }
            }
            if !finished {
                for parked in parked(tx, root)? {
                    wake(tx, parked)?;
                }
            }
            tx.event(EventKind::RunWaiting { run: root })?;
            view(tx, root)?.ok_or(StorageError::Superseded)
        })
    }

    pub fn progress_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        arguments: &serde_json::Value,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let root = execution.run;
            let output = match serde_json::from_value::<Progress>(arguments.clone()) {
                Err(error) => Err(format!("invalid arguments: {error}")),
                Ok(update) => check_update(tx, root, &update)?,
            };
            if output.is_ok()
                && let Some(id) = arguments["id"].as_str()
            {
                tx.execute(
                    "UPDATE objectives SET checks = json_remove(checks, '$.\"' || ?2 || '\"')
                     WHERE run_id = ?1 AND checks IS NOT NULL",
                    params![root.to_string(), id.trim()],
                )?;
            }
            let (succeeded, text) = match output {
                Ok(text) => (true, text),
                Err(error) => (false, format!("error: {error}")),
            };
            let session = execution.session.to_string();
            super::finish::answer_call(
                tx,
                root,
                &session,
                &operation.to_string(),
                call,
                succeeded,
                &text,
            )
        })
    }

    pub fn stop_helper_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        cited: &str,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let child: Option<(String, String)> = tx
                .query_row(
                    "SELECT c.id, c.status FROM runs c JOIN tool_operations o ON o.id = c.parent_operation
                     WHERE c.parent_run = ?1 AND o.call_id = ?2 AND o.superseded = 0",
                    params![execution.run.to_string(), cited],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let (succeeded, text) = match child {
                None => (false, format!("error: no helper was assigned in {cited}")),
                Some((child, status)) => {
                    let state = RunState::parse(&status).ok_or(StorageError::Value(status))?;
                    if super::is_terminal(state) {
                        (true, "that helper had already finished".to_owned())
                    } else {
                        finish(tx, parse_id(child)?, RunState::Cancelled, None, Some("stopped by the coordinator"))?;
                        (true, "stopped; anything it already reported is kept".to_owned())
                    }
                }
            };
            let session = execution.session.to_string();
            super::finish::answer_call(tx, execution.run, &session, &operation.to_string(), call, succeeded, &text)
        })
    }

    pub fn wanted_checks(
        &mut self,
        execution: &Execution,
    ) -> Result<Vec<(String, String, String)>, StorageError> {
        self.write(|tx| {
            let mut statement = tx.prepare_cached(
                "SELECT o.arguments_json FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
                   AND o.superseded = 0 ORDER BY o.rowid",
            )?;
            let mut checks = BTreeMap::new();
            for arguments in
                statement.query_map([execution.run.to_string()], |row| row.get::<_, String>(0))?
            {
                if let Ok(update) = serde_json::from_str::<Progress>(&arguments?)
                    && let Some(check) = update.check
                {
                    checks.insert(update.id, (check.path, check.contains));
                }
            }
            Ok(checks
                .into_iter()
                .map(|(id, (path, contains))| (id, path, contains))
                .collect())
        })
    }

    pub fn record_checks(
        &mut self,
        execution: &Execution,
        results: &[(String, bool)],
    ) -> Result<(), StorageError> {
        let map: BTreeMap<&str, bool> = results.iter().map(|(id, ok)| (id.as_str(), *ok)).collect();
        let json = serde_json::to_string(&map)?;
        self.write(|tx| {
            owned(tx, execution)?;
            tx.execute(
                "UPDATE objectives SET checks = ?2 WHERE run_id = ?1",
                params![execution.run.to_string(), json],
            )?;
            Ok(())
        })
    }
}

fn check_update(
    tx: &Tx<'_>,
    root: RunId,
    update: &Progress,
) -> Result<Result<String, String>, StorageError> {
    let Some(state) = RequirementState::parse(&update.state) else {
        return Ok(Err(
            "state must be pending, done, blocked or dropped".to_owned()
        ));
    };
    let id = update.id.trim();
    if id.is_empty() || id.len() > 40 || update.text.as_ref().is_some_and(|t| t.len() > MAX_TEXT) {
        return Ok(Err(format!(
            "give a short id and at most {MAX_TEXT} characters of text"
        )));
    }
    let known = requirements(tx, root)?;
    if !known.iter().any(|r| r.id == id) {
        if update.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
            return Ok(Err(format!("`{id}` is new; describe it in `text`")));
        }
        if known.len() >= MAX_REQUIREMENTS {
            return Ok(Err(format!("at most {MAX_REQUIREMENTS} requirements")));
        }
    }
    let mut missing = Vec::new();
    for call in &update.evidence {
        if !cited(tx, root, call)? {
            missing.push(call.as_str());
        }
    }
    if !missing.is_empty() {
        return Ok(Err(format!(
            "not usable as evidence: {} (cite the ids of your own successful tool calls or of finished helper reports)",
            missing.join(", ")
        )));
    }
    if let Some(check) = &update.check
        && (check.path.trim().is_empty() || check.contains.is_empty())
    {
        return Ok(Err(
            "a check needs a path and the text it must contain".to_owned()
        ));
    }
    let revision = revision(tx, root)?;
    Ok(Ok(format!(
        "recorded {id}: {} (revision {revision})",
        state.as_str()
    )))
}

#[cfg(test)]
mod tests {
    use super::recorded;

    #[test]
    fn the_revision_is_read_back_from_what_was_recorded() {
        assert_eq!(recorded("recorded r1: done (revision 3)"), Some(3));
        assert_eq!(recorded("\"recorded r1: done (revision 12)\""), Some(12));
        assert_eq!(recorded("error: nope"), None);
    }
}
