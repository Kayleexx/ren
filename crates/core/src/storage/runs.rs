//! Client-facing run operations: submit, cancel, list and read conversations.

use super::{
    Database, StorageError, Tx, execution::pin_config, finish::finish, freshness::age_reports,
    parse_id,
};
use crate::{guard, tool::Tool};
use protocol::{
    AgentId, AgentName, AgentView, CheckResult, CheckView, ErrorKind, EventKind, FailedCall,
    MessageId, MessageView, ReportView, RequestId, Role, RunId, RunView, SessionId, TaskId,
    TaskText, Timestamp, WorkspaceId,
    state::{AgentState, RunState},
};
use rusqlite::{OptionalExtension, Row, params};

/// Bound on one agent's queued and running work.
pub const MAX_PENDING_RUNS: u32 = 32;
const LIST_INPUT_CHARS: usize = 200;
const CONVERSATION_BYTES: usize = 384 * 1024;
const MESSAGE_BYTES: usize = 32 * 1024;

// CROSS JOIN keeps `runs` outermost, so listing walks newest first and stops at the limit.
pub(super) const SELECT_RUN: &str =
    "SELECT r.id, a.name, r.input, r.status, r.result, r.error, r.created_at, r.parent_run,
        coalesce((SELECT wait_reason FROM tasks WHERE run_id = r.id),
            CASE WHEN r.status = 'running'
                AND EXISTS (SELECT 1 FROM tasks WHERE run_id = r.id AND status = 'ready')
                AND EXISTS (SELECT 1 FROM runs o JOIN sessions p ON p.id = o.session_id
                    JOIN tasks t ON t.run_id = o.id
                    WHERE p.agent_id = s.agent_id AND o.status = 'running'
                        AND t.status = 'running')
            THEN 'turn' END,
            CASE WHEN r.status = 'queued' AND r.hurried
                AND EXISTS (SELECT 1 FROM runs o JOIN sessions p ON p.id = o.session_id
                    WHERE p.agent_id = s.agent_id AND o.status IN ('running', 'waiting'))
            THEN 'hurried' END), r.generation > 0,
        r.outdated OR coalesce((SELECT json_extract(k.verdict_json, '$.holding')
            IN ('changed', 'broken') FROM kept k WHERE k.run_id = r.id), 0),
        (SELECT coalesce(json_extract(k.verdict_json, '$.holding'), 'unproven')
            FROM kept k WHERE k.run_id = r.id),
        CASE WHEN r.status = 'completed'
            THEN coalesce((SELECT unmet FROM objectives WHERE run_id = r.id), 0) ELSE 0 END,
        CASE WHEN d.id IS NULL
            THEN (SELECT count(DISTINCT path) FROM edits WHERE run_id = r.id AND state = 'written')
            ELSE (SELECT count(*) FROM draft_files f WHERE f.draft_id = d.id AND (d.state = 'open'
                AND (f.base IS NOT f.content OR EXISTS
                    (SELECT 1 FROM clashes c WHERE c.draft_id = d.id AND c.path = f.path))
                OR d.state IN ('applying', 'applied', 'undoing') AND f.step IN ('pending', 'done'))) END,
        CASE WHEN d.id IS NULL
            THEN (SELECT json_group_array(path) FROM (SELECT DISTINCT path FROM edits
                WHERE run_id = r.id AND state = 'written' ORDER BY path LIMIT 3))
            ELSE (SELECT json_group_array(path) FROM (SELECT f.path FROM draft_files f
                WHERE f.draft_id = d.id AND (d.state = 'open'
                AND (f.base IS NOT f.content OR EXISTS
                    (SELECT 1 FROM clashes c WHERE c.draft_id = d.id AND c.path = f.path))
                OR d.state IN ('applying', 'applied', 'undoing') AND f.step IN ('pending', 'done'))
                ORDER BY f.path LIMIT 3)) END,
        CASE WHEN d.id IS NULL
            THEN (SELECT count(DISTINCT u.path) FROM edits u
                WHERE u.run_id = r.id AND u.state = 'undone' AND NOT EXISTS (SELECT 1 FROM edits w
                    WHERE w.run_id = r.id AND w.path = u.path AND w.state = 'written'))
            ELSE (SELECT count(*) FROM draft_files f WHERE f.draft_id = d.id
                AND d.state IN ('applied', 'undone') AND f.step IS NULL AND f.was IS NOT f.put) END,
        (SELECT view_json FROM task_checks c WHERE c.run_id = r.id AND c.view_json IS NOT NULL
            ORDER BY c.place DESC LIMIT 1),
        (SELECT json_group_array(what) FROM (
            SELECT command || iif(place = 0, ' (before the change)', '') AS what
                FROM task_checks WHERE run_id = r.id
                AND json_extract(ran_json, '$.unrun') IS NULL
            UNION ALL
            SELECT substr(json_extract(o.arguments_json, '$.command'), 1, 400)
                || CASE WHEN o.outcome_json IS NULL THEN ' (stopped)'
                    WHEN o.status = 'failed' THEN ' (failed)' ELSE '' END
                || coalesce(char(31) || (SELECT p.unkept FROM proofs p
                    WHERE p.operation_id = o.id), '')
            FROM tasks k JOIN tool_operations o ON o.task_id = k.id
            WHERE k.run_id IN (WITH RECURSIVE below (id) AS (SELECT r.id
                    UNION ALL SELECT c.id FROM runs c JOIN below b ON c.parent_run = b.id)
                    SELECT id FROM below)
                AND o.tool = 'run_command'
                AND (substr(o.outcome_json, 1, 7) != '\"error:'
                    OR o.outcome_json IS NULL AND o.status = 'failed' AND NOT EXISTS
                        (SELECT 1 FROM approvals a WHERE a.operation_id = o.id
                             AND a.status != 'allowed')))),
        (WITH RECURSIVE under (id) AS (SELECT r.id
             UNION ALL SELECT c.id FROM runs c JOIN under u ON c.parent_run = u.id)
         SELECT json_group_array(json_array(o.rowid, o.tool,
                    coalesce(json_extract(o.arguments_json, '$.query'),
                             json_extract(o.arguments_json, '$.url'), ''),
                    o.status, substr(o.outcome_json, 1, 40)))
         FROM under JOIN tasks k ON k.run_id = under.id
         JOIN tool_operations o ON o.task_id = k.id
         WHERE o.tool IN ('web_search', 'web_fetch') AND o.outcome_json IS NOT NULL),
        d.state, r.cut,
        d.hash IS NOT NULL AND d.hash IS NOT (SELECT json_extract(c.ran_json, '$.draft')
            FROM task_checks c WHERE c.run_id = r.id AND c.view_json IS NOT NULL
            ORDER BY c.place DESC LIMIT 1),
        CASE WHEN d.state = 'applied'
            THEN (SELECT json_group_array(path) FROM (SELECT f.path FROM draft_files f
                WHERE f.draft_id = d.id AND (f.step IS NULL OR f.step = 'left')
                AND f.was IS f.put AND f.base IS NOT f.content ORDER BY f.path LIMIT 3))
            ELSE '[]' END,
        (SELECT missing FROM objectives WHERE run_id = r.id)
    FROM runs r CROSS JOIN sessions s ON s.id = r.session_id
    CROSS JOIN agents a ON a.id = s.agent_id
    LEFT JOIN draft_runs x ON x.run_id = r.id LEFT JOIN drafts d ON d.id = x.draft_id";

fn usual(tx: &Tx<'_>, run: RunId) -> Result<protocol::Budget, StorageError> {
    let config: String = tx.query_row(
        "SELECT config_json FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let config: super::RunConfig = serde_json::from_str(&config)?;
    Ok(protocol::Preset::Standard.budget(&config.model))
}

pub(super) fn submit_in(
    tx: &Tx<'_>,
    agent: &AgentView,
    text: &TaskText,
    request: RequestId,
    objective: Option<&protocol::Budget>,
    continues: Option<RunId>,
) -> Result<(RunId, AgentId), StorageError> {
    if agent.status == AgentState::Disabled {
        return Err(StorageError::rejected(
            ErrorKind::InvalidInput,
            "agent is disabled",
        ));
    }
    let repeated: Option<(String, String)> = tx
        .query_row(
            "SELECT id, input FROM runs WHERE request_id = ?1",
            [request.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if let Some((run, input)) = repeated {
        if input != text.as_str() {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "request id was already used for a different task",
            ));
        }
        return Ok((parse_id(run)?, agent.id));
    }
    let pending: u32 = tx.query_row(
        "SELECT count(*) FROM runs r JOIN sessions s ON s.id = r.session_id
         WHERE s.agent_id = ?1 AND r.status IN ('queued', 'running', 'waiting')",
        [agent.id.to_string()],
        |row| row.get(0),
    )?;
    if pending >= MAX_PENDING_RUNS {
        return Err(StorageError::rejected(
            ErrorKind::QueueFull,
            format!(
                "@{} already has {pending} unfinished tasks; wait or cancel some",
                agent.name
            ),
        ));
    }
    let session = match continues {
        Some(stopped) => super::objective::continuable(tx, stopped, agent.id)?,
        None => tx.session_of(agent.id)?,
    };
    let run = RunId::new(tx.new_id());
    tx.execute(
        "INSERT INTO runs (id, session_id, request_id, status, created_at, input, continues)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            run.to_string(),
            session.to_string(),
            request.to_string(),
            RunState::Queued.as_str(),
            tx.now().0,
            text.as_str(),
            continues.map(|stopped| stopped.to_string())
        ],
    )?;
    tx.execute(
        "INSERT INTO tasks (id, run_id, status, created_at) VALUES (?1, ?2, 'ready', ?3)",
        params![
            TaskId::new(tx.new_id()).to_string(),
            run.to_string(),
            tx.now().0
        ],
    )?;
    tx.execute(
        "INSERT INTO mailbox_messages (id, agent_id, body_json, enqueued_at)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            MessageId::new(tx.new_id()).to_string(),
            agent.id.to_string(),
            serde_json::json!({ "run_requested": run }).to_string(),
            tx.now().0
        ],
    )?;
    // Pinned now: switching models later must not redirect work already sent.
    pin_config(tx, run)?;
    let budget = match objective {
        Some(budget) => *budget,
        None => usual(tx, run)?,
    };
    super::objective::create(tx, run, text.as_str(), &budget, objective.is_some())?;
    tx.event(EventKind::RunQueued { run })?;
    Ok((run, agent.id))
}

impl Database {
    /// Durably queues a task. Returning means it is committed; retrying the same request is safe.
    pub fn submit(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        text: &TaskText,
        request: RequestId,
    ) -> Result<(RunId, AgentId), StorageError> {
        self.submit_with(workspace, agent, text, request, None, None)
    }

    /// The user wants this answered before the agent's current task goes on.
    pub fn hurry_queued(&mut self, run: RunId) -> Result<AgentId, StorageError> {
        self.write(|tx| {
            let agent: Option<String> = tx
                .query_row(
                    "UPDATE runs SET hurried = 1 WHERE id = ?1 AND status = 'queued'
                     RETURNING (SELECT agent_id FROM sessions WHERE id = session_id)",
                    [run.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let gone =
                || StorageError::rejected(ErrorKind::InvalidInput, "it is no longer waiting");
            parse_id(agent.ok_or_else(gone)?)
        })
    }

    pub fn hurry(&mut self, run: RunId) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute(
                "UPDATE runs SET hurried = 1 WHERE id = ?1",
                [run.to_string()],
            )?;
            Ok(())
        })
    }

    pub fn submit_with(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        text: &TaskText,
        request: RequestId,
        objective: Option<&protocol::Budget>,
        continues: Option<RunId>,
    ) -> Result<(RunId, AgentId), StorageError> {
        let agent = self.agent(workspace, agent)?;
        self.write(|tx| submit_in(tx, &agent, text, request, objective, continues))
    }

    /// Cancels unfinished work, including what it delegated. A finished run is left as it is.
    pub fn cancel(&mut self, run: RunId) -> Result<RunView, StorageError> {
        if !is_terminal(self.run(run)?.status) {
            self.write(|tx| finish(tx, run, RunState::Cancelled, None, None))?;
        }
        self.run(run)
    }

    pub fn run(&self, id: RunId) -> Result<RunView, StorageError> {
        let found = self
            .connection
            .query_row(
                &format!("{SELECT_RUN} WHERE r.id = ?1"),
                [id.to_string()],
                raw_run,
            )
            .optional()?;
        match found {
            Some(raw) => raw.view(),
            None => Err(StorageError::rejected(ErrorKind::NotFound, "unknown run")),
        }
    }

    /// Unfinished work across every workspace.
    pub fn unfinished_runs(&self) -> Result<u32, StorageError> {
        Ok(self.connection.query_row(
            "SELECT (SELECT count(*) FROM runs INDEXED BY runs_unfinished
                      WHERE status IN ('queued', 'running'))
                  + (SELECT count(*) FROM runs INDEXED BY runs_waiting WHERE status = 'waiting')",
            [],
            |row| row.get(0),
        )?)
    }

    /// Newest first, with long inputs shortened and results omitted.
    pub fn list_runs(
        &self,
        workspace: WorkspaceId,
        limit: u32,
    ) -> Result<Vec<RunView>, StorageError> {
        let mut statement = self.connection.prepare(&format!(
            "{SELECT_RUN} WHERE a.workspace_id = ?1 ORDER BY r.rowid DESC LIMIT ?2"
        ))?;
        let rows = statement
            .query_map(params![workspace.to_string(), limit.min(100)], raw_run)?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|raw| {
                let mut view = raw.view()?;
                view.input = view.input.chars().take(LIST_INPUT_CHARS).collect();
                view.result = None;
                Ok(view)
            })
            .collect()
    }

    pub fn new_session(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
    ) -> Result<(), StorageError> {
        let agent = self.agent(workspace, agent)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO sessions (id, agent_id, created_at, opened)
                 VALUES (?1, ?2, ?3, (SELECT coalesce(max(opened), 0) + 1 FROM sessions))",
                params![
                    SessionId::new(tx.new_id()).to_string(),
                    agent.id.to_string(),
                    tx.now().0
                ],
            )?;
            tx.event(EventKind::SessionStarted { agent: agent.id })?;
            Ok(())
        })
    }

    /// The newest part of the agent's current session, oldest first. Tool output is omitted.
    pub fn conversation(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
    ) -> Result<Vec<MessageView>, StorageError> {
        let agent = self.agent(workspace, agent)?;
        self.write(|tx| {
            let session = tx.session_of(agent.id)?;
            age_reports(tx, &session.to_string())
        })?;
        // Queued runs have no message yet; their input is shown from the run itself.
        let mut statement = self.connection.prepare(
            "WITH current AS
                (SELECT id FROM sessions
                 WHERE agent_id = ?1 AND delegated = 0 AND archived = 0
                 ORDER BY opened DESC, rowid DESC LIMIT 1),
             recent AS
                (SELECT id FROM runs WHERE session_id IN current ORDER BY rowid DESC LIMIT 50)
             SELECT r.id, r.status, m.role, m.content, m.tool_calls_json, r.rowid, m.seq,
                    r.asked, r.outdated
                FROM session_messages m JOIN runs r ON r.id = m.run_id
                WHERE m.run_id IN recent AND m.role != 'tool' AND m.superseded = 0
             UNION ALL
             SELECT r.id, r.status, 'user', r.input, NULL, r.rowid, 0, 0, 0 FROM runs r
                WHERE r.id IN recent
                AND NOT EXISTS (SELECT 1 FROM session_messages m WHERE m.run_id = r.id)
             ORDER BY 6 DESC, 7 DESC",
        )?;
        let mut rows = statement.query([agent.id.to_string()])?;
        let mut answered = self.connection.prepare_cached(
            "SELECT tool_call_id, substr(content, 1, 248)
             FROM session_messages INDEXED BY session_messages_by_run
             WHERE run_id = ?1 AND seq > ?2 AND role = 'tool' AND superseded = 0
                 AND seq < coalesce(
                     (SELECT min(seq) FROM session_messages INDEXED BY session_messages_by_run
                      WHERE run_id = ?1 AND seq > ?2 AND role = 'assistant' AND superseded = 0),
                     9223372036854775807)",
        )?;
        let mut messages = Vec::new();
        let mut ended = std::collections::HashSet::new();
        let mut bytes = 0;
        while let Some(row) = rows.next()? {
            let status: String = row.get(1)?;
            let role: String = row.get(2)?;
            let mut content: String = row.get(3)?;
            let calls: Option<String> = row.get(4)?;
            truncate(&mut content, MESSAGE_BYTES);
            let mut calls: Vec<crate::model::ToolCall> = match calls {
                Some(json) => serde_json::from_str(&json)?,
                None => Vec::new(),
            };
            calls.retain(|call| call.name != Tool::NoteDecision.name());
            let tools = calls.iter().map(crate::model::ToolCall::summary).collect();
            let results: Vec<(String, String)> = if calls.is_empty() {
                Vec::new()
            } else {
                let at = params![row.get::<_, String>(0)?, row.get::<_, i64>(6)?];
                answered
                    .query_map(at, |row| Ok((row.get(0)?, row.get(1)?)))?
                    .collect::<Result<_, _>>()?
            };
            let result = |at: usize| results.iter().find(|(id, _)| *id == calls[at].id);
            let failed = (0..calls.len())
                .filter_map(|at| {
                    let why = why_failed(&calls[at].name, &result(at)?.1)?;
                    Some(FailedCall { at, why })
                })
                .collect();
            let unfinished = (0..calls.len())
                .filter(|at| result(*at).is_none())
                .collect();
            bytes += content.len();
            if bytes > CONVERSATION_BYTES {
                break;
            }
            let run: RunId = parse_id(row.get(0)?)?;
            let asked: bool = row.get(7)?;
            let report = if asked && role == "assistant" {
                self.report_of(run, row.get(8)?)?
            } else {
                None
            };
            let status = RunState::parse(&status).ok_or(StorageError::Value(status))?;
            if super::replies::shown(status)
                && ended.insert(run)
                && let Some(mut content) = self.unfinished_reply(run)?
            {
                truncate(&mut content, MESSAGE_BYTES);
                bytes += content.len();
                messages.push(MessageView {
                    run,
                    run_status: status,
                    role: Role::Assistant,
                    content,
                    tools: Vec::new(),
                    failed: Vec::new(),
                    unfinished: Vec::new(),
                    incomplete: true,
                    report: None,
                });
            }
            messages.push(MessageView {
                report,
                run,
                run_status: status,
                role: Role::parse(&role).ok_or(StorageError::Value(role))?,
                content,
                tools,
                failed,
                unfinished,
                incomplete: false,
            });
        }
        messages.reverse();
        Ok(messages)
    }

    fn report_of(&self, run: RunId, outdated: bool) -> Result<Option<ReportView>, StorageError> {
        let found: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT c.id, a.name FROM runs c JOIN sessions s ON s.id = c.session_id
                 JOIN agents a ON a.id = s.agent_id WHERE c.parent_run = ?1",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found
            .map(|(child, name)| {
                Ok(ReportView {
                    helper: AgentName::try_from(name.clone())
                        .map_err(|_| StorageError::Value(name))?,
                    run: parse_id(child)?,
                    outdated,
                })
            })
            .transpose()
    }
}

impl Tx<'_> {
    pub(super) fn session_of(&self, agent: AgentId) -> Result<SessionId, StorageError> {
        let current: Option<String> = self
            .query_row(
                "SELECT id FROM sessions
                 WHERE agent_id = ?1 AND delegated = 0 AND archived = 0
                 ORDER BY opened DESC, rowid DESC LIMIT 1",
                [agent.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = current {
            return parse_id(id);
        }
        let id = SessionId::new(self.new_id());
        self.execute(
            "INSERT INTO sessions (id, agent_id, created_at) VALUES (?1, ?2, ?3)",
            params![id.to_string(), agent.to_string(), self.now().0],
        )?;
        Ok(id)
    }
}

pub(crate) const fn is_terminal(status: RunState) -> bool {
    matches!(
        status,
        RunState::Completed | RunState::Failed | RunState::Cancelled
    )
}

pub(super) fn truncate(text: &mut String, limit: usize) {
    if text.len() > limit {
        text.truncate(text.floor_char_boundary(limit));
        text.push_str(" […]");
    }
}

fn why_failed(tool: &str, result: &str) -> Option<String> {
    if tool == Tool::Progress.name() {
        let refused = result.lines().all(|line| line.starts_with("error: "));
        return refused.then(|| "the task list was not updated".to_owned());
    }
    if let Some(why) = result.strip_prefix("error: ") {
        return Some(why.to_owned());
    }
    let ended = ["exit status ", "stopped at a limit"];
    let first = result.lines().next()?;
    (tool == Tool::RunCommand.name() && ended.iter().any(|way| first.starts_with(way)))
        .then(|| first.to_owned())
}

fn sent(mut calls: Vec<(i64, String, String, String, String)>) -> Vec<String> {
    calls.sort_by_key(|call| call.0);
    let kept = format!("\"error: {}", guard::NOT_SENT);
    let shown = calls.into_iter().map(|(_, tool, text, status, outcome)| {
        let search = tool == "web_search";
        let what = if search { format!("\"{text}\"") } else { text };
        if outcome.starts_with(&kept) || outcome.starts_with("\"error: the user denied") {
            let verb = if search { "search" } else { "open" };
            return format!("did not {verb} {what}");
        }
        let verb = if search { "searched" } else { "opened" };
        let failed = if status == "succeeded" {
            ""
        } else {
            " (failed)"
        };
        format!("{verb} {what}{failed}")
    });
    shown.collect()
}

fn told(what: String) -> String {
    let Some((said, unkept)) = what.split_once('\u{1f}') else {
        return what;
    };
    let ours = unkept
        .split(", ")
        .any(|one| !one.ends_with("(build output)"));
    let ended = said.ends_with(" (failed)") || said.ends_with(" (stopped)");
    match ours && !ended {
        true => format!("{said} (not all files kept)"),
        false => said.to_owned(),
    }
}

fn counted(ran: Vec<String>) -> Vec<String> {
    let mut seen: Vec<(String, u32)> = Vec::new();
    for what in ran.into_iter().map(told) {
        match seen.iter_mut().find(|(known, _)| *known == what) {
            Some((_, times)) => *times += 1,
            None => seen.push((what, 1)),
        }
    }
    seen.into_iter()
        .map(|(what, times)| match times {
            1 => what,
            times => format!("{what} ({times} times)"),
        })
        .collect()
}

struct RawRun {
    id: String,
    agent: String,
    input: String,
    status: String,
    result: Option<String>,
    error: Option<String>,
    created_at: i64,
    parent: Option<String>,
    wait: Option<String>,
    repaired: bool,
    outdated: bool,
    kept: Option<String>,
    unmet: u8,
    changed: u32,
    files: String,
    undone: u32,
    check: Option<String>,
    ran: String,
    web: String,
    draft: Option<String>,
    cut: bool,
    stale: bool,
    left_out: String,
    missing: Option<String>,
}

fn expired(mut check: Box<CheckView>) -> Box<CheckView> {
    if check.result != CheckResult::NotChecked {
        check.result = CheckResult::NotChecked;
        check.said = format!(
            "`{}` has not run on these changes as they are now",
            check.command
        );
    }
    check
}

fn raw_run(row: &Row<'_>) -> rusqlite::Result<RawRun> {
    Ok(RawRun {
        id: row.get(0)?,
        agent: row.get(1)?,
        input: row.get(2)?,
        status: row.get(3)?,
        result: row.get(4)?,
        error: row.get(5)?,
        created_at: row.get(6)?,
        parent: row.get(7)?,
        wait: row.get(8)?,
        repaired: row.get(9)?,
        outdated: row.get(10)?,
        kept: row.get(11)?,
        unmet: row.get(12)?,
        changed: row.get(13)?,
        files: row.get(14)?,
        undone: row.get(15)?,
        check: row.get(16)?,
        ran: row.get(17)?,
        web: row.get(18)?,
        draft: row.get(19)?,
        cut: row.get(20)?,
        stale: row.get(21)?,
        left_out: row.get(22)?,
        missing: row.get(23)?,
    })
}

impl RawRun {
    fn view(self) -> Result<RunView, StorageError> {
        Ok(RunView {
            left_out: serde_json::from_str(&self.left_out)?,
            missing: self
                .missing
                .map_or_else(Vec::new, |text| text.lines().map(str::to_owned).collect()),
            repaired: self.repaired,
            outdated: self.outdated,
            unmet: self.unmet == super::objective::PARTS_LEFT,
            unshown: self.unmet == super::objective::NOT_SHOWN,
            changed: self.changed,
            files: serde_json::from_str(&self.files)?,
            undone: self.undone,
            check: self
                .check
                .and_then(|json| serde_json::from_str(&json).ok())
                .map(|check| if self.stale { expired(check) } else { check }),
            ran: counted(serde_json::from_str(&self.ran)?),
            web: sent(serde_json::from_str(&self.web)?),
            draft: self.draft.as_deref().map(super::draft::state),
            cut: self.cut && self.status == RunState::Completed.as_str(),
            kept: self
                .kept
                .and_then(|word| serde_json::from_value(serde_json::Value::String(word)).ok()),
            id: parse_id(self.id)?,
            agent: AgentName::try_from(self.agent.clone())
                .map_err(|_| StorageError::Value(self.agent))?,
            input: self.input,
            status: RunState::parse(&self.status).ok_or(StorageError::Value(self.status))?,
            result: self.result,
            error: self.error,
            created_at: Timestamp(self.created_at),
            parent: self.parent.map(parse_id).transpose()?,
            waiting: self.wait.as_deref().map(|reason| {
                match reason {
                    "permission" => "waiting for your permission",
                    "input" => "stopped until you decide",
                    "turn" => "next, after this agent's other task",
                    "hurried" => "queued, moved up",
                    "dependency" => "waiting on other agents",
                    _ => "waiting for resources",
                }
                .to_owned()
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::why_failed;

    #[test]
    fn a_refused_list_update_is_told_without_its_inner_words() {
        let refused = "error: r1 not recorded: not usable as evidence: c9 (give the id)";
        assert_eq!(
            why_failed("progress", refused).as_deref(),
            Some("the task list was not updated")
        );
        let partly = format!("{refused}\nrecorded r2: done (revision 2)");
        assert_eq!(why_failed("progress", &partly), None);
    }
}
