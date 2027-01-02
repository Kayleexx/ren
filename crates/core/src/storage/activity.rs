//! What happened while a client was away, and the detail of one run.

use super::{Database, StorageError, parse_id, runs::SELECT_RUN};
use protocol::{
    ActivityItem, ActivityKind, ActivityView, AgentName, ApprovalKind, ApprovalView, EventCursor,
    EventKind, ObjectiveStop, RunId, RunReport, RunStep, StoppedView, WorkspaceId,
};
use rusqlite::params;

/// A client away longer than this sees only the latest.
const MAX_ITEMS: usize = 30;

impl Database {
    /// Open questions, and what changed after `after`. `START` asks for the questions only.
    pub fn activity(
        &self,
        workspace: WorkspaceId,
        after: EventCursor,
    ) -> Result<ActivityView, StorageError> {
        let cursor = EventCursor(self.connection.query_row(
            "SELECT coalesce(max(cursor), 0) FROM events",
            [],
            |row| row.get(0),
        )?);
        let approvals = self.approvals("a.workspace_id = ?1", &workspace.to_string())?;
        let mut items: Vec<ActivityItem> = Vec::new();
        if after > EventCursor::START {
            let mut statement = self.connection.prepare_cached(
                "SELECT kind_json FROM events WHERE cursor > ?1 ORDER BY cursor DESC LIMIT 500",
            )?;
            let mut rows = statement.query([after.0])?;
            while let Some(row) = rows.next()? {
                let json: String = row.get(0)?;
                let (run, kind) = match serde_json::from_str(&json)? {
                    EventKind::RunCompleted { run } => (run, ActivityKind::Completed),
                    EventKind::RunFailed { run } => (run, ActivityKind::Failed),
                    EventKind::RunRecovered { run } => (run, ActivityKind::Recovered),
                    EventKind::RunRepaired { run } => (run, ActivityKind::Repaired),
                    EventKind::RunWaiting { run } => (run, ActivityKind::Waiting),
                    _ => continue,
                };
                // Only a run's latest news is worth telling.
                if items.iter().any(|item| item.run.id == run) {
                    continue;
                }
                if let Some(view) = self.run_in(workspace, run)? {
                    items.push(ActivityItem { kind, run: view });
                }
                if items.len() == MAX_ITEMS {
                    break;
                }
            }
            // What needs the user comes first.
            items.sort_by_key(|item| {
                !matches!(item.kind, ActivityKind::Waiting | ActivityKind::Failed)
            });
        }
        let proposals = self.connection.query_row(
            "SELECT count(*) FROM learned_connections p JOIN memories m ON m.id = p.memory_id
             WHERE m.workspace_id = ?1 AND m.status = 'proposed'",
            [workspace.to_string()],
            |row| row.get(0),
        )?;
        let mut interrupted = Vec::new();
        for run in self.interrupted(workspace)? {
            interrupted.push(self.listed(run)?);
        }
        let mut reviews = Vec::new();
        for run in self.reviews(workspace)? {
            reviews.push(self.run(run)?);
        }
        Ok(ActivityView {
            reviews,
            interrupted,
            cursor,
            approvals,
            stopped: self.stopped(workspace)?,
            broken: self.broken(workspace)?,
            items,
            proposals,
        })
    }

    fn stopped(&self, workspace: WorkspaceId) -> Result<Vec<StoppedView>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT o.run_id, a.name, substr(o.goal, 1, 200), o.stop,
                    (SELECT count(*) FROM tasks t JOIN attempts e ON e.task_id = t.id
                     WHERE t.run_id = o.run_id)
             FROM objectives o JOIN runs r ON r.id = o.run_id
             JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
             WHERE o.stop IS NOT NULL AND o.stop != 'paused' AND a.workspace_id = ?1
               AND r.status IN ('queued', 'running', 'waiting')
             ORDER BY o.created_at LIMIT 50",
        )?;
        let mut rows = statement.query([workspace.to_string()])?;
        let mut stopped = Vec::new();
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let stop: String = row.get(3)?;
            stopped.push(StoppedView {
                run: parse_id(row.get(0)?)?,
                agent: AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))?,
                goal: row.get(2)?,
                stop: ObjectiveStop::parse(&stop).ok_or(StorageError::Value(stop))?,
                episode: row.get(4)?,
            });
        }
        Ok(stopped)
    }

    fn run_in(
        &self,
        workspace: WorkspaceId,
        run: RunId,
    ) -> Result<Option<protocol::RunView>, StorageError> {
        let belongs: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id WHERE r.id = ?1 AND a.workspace_id = ?2)",
            params![run.to_string(), workspace.to_string()],
            |row| row.get(0),
        )?;
        belongs.then(|| self.listed(run)).transpose()
    }

    fn listed(&self, run: RunId) -> Result<protocol::RunView, StorageError> {
        let mut view = self.run(run)?;
        view.input = view.input.chars().take(200).collect();
        view.result = None;
        Ok(view)
    }

    fn approvals(&self, filter: &str, value: &str) -> Result<Vec<ApprovalView>, StorageError> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT p.operation_id, p.run_id, a.name,
                    CASE WHEN o.tool = 'run_command'
                             AND json_extract(o.arguments_json, '$.packages') IS 1
                        THEN 'install_packages' ELSE o.tool END,
                    o.arguments_json, p.kind, p.target,
                    e.path, e.added, e.removed, e.before_hash IS NULL AS creates, e.risk, e.state
             FROM approvals p JOIN tool_operations o ON o.id = p.operation_id
             LEFT JOIN edits e ON e.operation_id = o.id
             JOIN runs r ON r.id = p.run_id JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id
             WHERE p.status = 'pending' AND {filter} ORDER BY p.rowid LIMIT 50"
        ))?;
        let mut rows = statement.query([value])?;
        let mut approvals = Vec::new();
        while let Some(row) = rows.next()? {
            let name: String = row.get(2)?;
            let kind: String = row.get(5)?;
            let tool: String = row.get(3)?;
            let arguments: String = row.get(4)?;
            let target: Option<String> = row.get(6)?;
            let file = target.as_deref().filter(|_| tool != "web_fetch");
            let folder = file.map(|target| {
                let path = std::path::Path::new(target);
                match tool.as_str() {
                    "read_file" => path.parent().unwrap_or(path),
                    _ => path,
                }
                .to_string_lossy()
                .into_owned()
            });
            let run = parse_id(row.get(1)?)?;
            let exposed = matches!(tool.as_str(), "web_search" | "install_packages")
                && super::origin::read_by(&self.connection, run)?.untrusted();
            approvals.push(ApprovalView {
                exposed,
                target,
                folder,
                edit: super::edits::listed(row)?,
                operation: parse_id(row.get(0)?)?,
                run,
                agent: AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))?,
                tool,
                arguments: arguments.chars().take(2000).collect(),
                kind: ApprovalKind::parse(&kind).ok_or(StorageError::Value(kind))?,
            });
        }
        Ok(approvals)
    }

    /// Everything recorded about one run, oldest step first.
    pub fn inspect_run(&self, run: RunId) -> Result<RunReport, StorageError> {
        let view = self.run(run)?;
        let count = |sql: &str| -> Result<u32, StorageError> {
            Ok(self
                .connection
                .query_row(sql, [run.to_string()], |row| row.get(0))?)
        };
        let attempts = count(
            "SELECT count(*) FROM attempts a JOIN tasks t ON t.id = a.task_id WHERE t.run_id = ?1",
        )?;
        let recoveries = count(
            "SELECT count(*) FROM attempts a JOIN tasks t ON t.id = a.task_id
             WHERE t.run_id = ?1 AND a.status = 'abandoned'",
        )?;
        let mut statement = self.connection.prepare(
            "SELECT 'model call' AS label, i.status, i.created_at AS at, i.rowid AS row,
                    NULL AS arguments, NULL AS why
             FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
             JOIN tasks t ON t.id = a.task_id WHERE t.run_id = ?1
             UNION ALL
             SELECT o.tool, o.status, o.created_at, o.rowid, o.arguments_json,
                    CASE WHEN o.status = 'failed' THEN json_extract(o.outcome_json, '$') END
             FROM tool_operations o JOIN tasks t ON t.id = o.task_id WHERE t.run_id = ?1
                 AND o.tool != 'note_decision'
             ORDER BY at, row LIMIT 200",
        )?;
        let steps = statement
            .query_map([run.to_string()], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get(1)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<String>>(5)?,
                ))
            })?
            .map(|step| {
                let (name, status, arguments, why) = step?;
                let label = match arguments {
                    Some(json) => crate::model::described(&name, serde_json::from_str(&json)?),
                    None => name,
                };
                let why = why.map(|why| {
                    let why = why.strip_prefix("error: ").unwrap_or(&why);
                    why.chars().take(240).collect()
                });
                Ok(RunStep { label, status, why })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let mut statement = self.connection.prepare(&format!(
            "{SELECT_RUN} WHERE r.parent_run = ?1 AND EXISTS (
                 SELECT 1 FROM tool_operations o
                 WHERE o.id = r.parent_operation AND o.superseded = 0
                   AND (o.invocation_id IS NULL OR EXISTS (SELECT 1 FROM session_messages m
                       WHERE m.invocation_id = o.invocation_id AND m.superseded = 0)))
             ORDER BY r.rowid"
        ))?;
        let ids = statement
            .query_map([run.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        let children = ids
            .into_iter()
            .map(|id| self.listed(parse_id(id)?))
            .collect::<Result<_, StorageError>>()?;
        let (redone, reason) = self.connection.query_row(
            "SELECT generation, redo_reason FROM runs WHERE id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        Ok(RunReport {
            kept: self.verdict(run)?,
            edits: self.edits_of(run)?,
            redone,
            reason,
            repairs: self.repairs(run)?,
            failures: self.failures(run)?,
            spent: self.spend(run)?,
            approvals: self.approvals("p.run_id = ?1", &run.to_string())?,
            run: view,
            attempts,
            recoveries,
            steps,
            children,
            objective: None,
            incomplete: self.unfinished_reply(run)?,
            diffs: self.diffs(run)?,
            test_output: self.test_output(run)?,
        })
    }

    fn failures(&self, run: RunId) -> Result<Vec<String>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT count(*), json_extract(i.request_json, '$.failure') AS why
             FROM tasks t CROSS JOIN attempts a ON a.task_id = t.id
             CROSS JOIN model_invocations i ON i.attempt_id = a.id
             WHERE t.run_id = ?1 AND i.status = 'failed' AND why IS NOT NULL
             GROUP BY why ORDER BY max(i.rowid) DESC LIMIT 5",
        )?;
        let found = statement
            .query_map([run.to_string()], |row| {
                Ok(format!(
                    "{}× {}",
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?
                ))
            })?
            .collect::<Result<_, _>>()?;
        Ok(found)
    }
}
