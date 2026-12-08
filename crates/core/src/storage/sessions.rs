use super::{Database, StorageError, parse_id, runs::truncate};
use protocol::{
    AgentName, ErrorKind, RunView, SessionChange, SessionId, SessionView, Timestamp, WorkspaceId,
};
use rusqlite::{OptionalExtension, params};

const MAX_SESSIONS: u32 = 100;
const MAX_TASKS: u32 = 30;
const TITLE_CHARS: usize = 80;
const EXCERPT_CHARS: usize = 120;

fn one_line(text: &str, chars: usize) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(chars)
        .collect()
}

fn around(text: &str, query: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let at = line.to_lowercase().find(&query.to_lowercase()).unwrap_or(0);
    let start = line.floor_char_boundary(at.saturating_sub(EXCERPT_CHARS / 3));
    let mut cut: String = line[start..].chars().take(EXCERPT_CHARS).collect();
    if start > 0 {
        cut.insert(0, '…');
    }
    cut
}

pub(super) fn pattern(query: &str) -> String {
    let escaped = query
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

impl Database {
    pub fn sessions(
        &self,
        workspace: WorkspaceId,
        query: Option<&str>,
        archived: bool,
    ) -> Result<Vec<SessionView>, StorageError> {
        let query = query.map(str::trim).filter(|q| !q.is_empty());
        let mut statement = self.connection.prepare(
            "WITH listed AS (
                 SELECT s.id, a.name, a.id AS agent, s.title, s.archived, s.opened, s.created_at,
                     (SELECT input FROM runs WHERE session_id = s.id ORDER BY rowid LIMIT 1) AS first,
                     (SELECT count(*) FROM runs WHERE session_id = s.id) AS tasks,
                     (SELECT max(created_at) FROM runs WHERE session_id = s.id) AS last,
                     s.id = (SELECT id FROM sessions c
                         WHERE c.agent_id = a.id AND c.delegated = 0 AND c.archived = 0
                         ORDER BY c.opened DESC, c.rowid DESC LIMIT 1) AS current,
                     (SELECT m.content FROM session_messages m JOIN runs r ON r.id = m.run_id
                         WHERE m.session_id = s.id AND m.role != 'tool' AND m.superseded = 0
                           AND r.withheld = 0 AND ?3 IS NOT NULL
                           AND m.content LIKE ?3 ESCAPE '\\'
                         ORDER BY m.seq DESC LIMIT 1) AS hit
                 FROM sessions s JOIN agents a ON a.id = s.agent_id
                 WHERE a.workspace_id = ?1 AND s.delegated = 0 AND s.archived = ?2)
             SELECT id, name, title, first, tasks, coalesce(last, created_at), coalesce(current, 0),
                 archived, hit
             FROM listed
             WHERE (tasks > 0 OR title IS NOT NULL)
               AND (?3 IS NULL OR hit IS NOT NULL OR title LIKE ?3 ESCAPE '\\'
                    OR name LIKE ?3 ESCAPE '\\' OR first LIKE ?3 ESCAPE '\\')
             ORDER BY coalesce(last, created_at) DESC LIMIT ?4",
        )?;
        let mut rows = statement.query(params![
            workspace.to_string(),
            archived,
            query.map(pattern),
            MAX_SESSIONS
        ])?;
        let mut sessions = Vec::new();
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let title: Option<String> = row.get(2)?;
            let first: Option<String> = row.get(3)?;
            let hit: Option<String> = row.get(8)?;
            sessions.push(SessionView {
                id: parse_id(row.get(0)?)?,
                agent: AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))?,
                title: title
                    .unwrap_or_else(|| one_line(first.as_deref().unwrap_or_default(), TITLE_CHARS)),
                tasks: row.get(4)?,
                updated_at: Timestamp(row.get(5)?),
                current: row.get(6)?,
                archived: row.get(7)?,
                excerpt: hit.zip(query).map(|(hit, query)| around(&hit, query)),
            });
        }
        Ok(sessions)
    }

    pub fn change_session(
        &mut self,
        workspace: WorkspaceId,
        session: SessionId,
        change: &SessionChange,
    ) -> Result<(), StorageError> {
        let id = session.to_string();
        self.write(|tx| {
            let agent: Option<String> = tx
                .query_row(
                    "SELECT a.id FROM sessions s JOIN agents a ON a.id = s.agent_id
                     WHERE s.id = ?1 AND a.workspace_id = ?2 AND s.delegated = 0",
                    params![id, workspace.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(agent) = agent else {
                return Err(StorageError::rejected(
                    ErrorKind::NotFound,
                    "unknown conversation",
                ));
            };
            match change {
                SessionChange::Open => tx.execute(
                    "UPDATE sessions SET archived = 0,
                         opened = (SELECT coalesce(max(opened), 0) + 1 FROM sessions)
                     WHERE id = ?1",
                    [&id],
                )?,
                SessionChange::Rename { title } => {
                    let title = one_line(title, TITLE_CHARS);
                    let title = (!title.is_empty()).then_some(title);
                    tx.execute(
                        "UPDATE sessions SET title = ?2 WHERE id = ?1",
                        params![id, title],
                    )?
                }
                SessionChange::Archive { archived } => tx.execute(
                    "UPDATE sessions SET archived = ?2 WHERE id = ?1",
                    params![id, archived],
                )?,
            };
            tx.event(protocol::EventKind::SessionStarted {
                agent: parse_id(agent)?,
            })?;
            Ok(())
        })
    }

    pub fn search_runs(
        &self,
        workspace: WorkspaceId,
        query: &str,
    ) -> Result<Vec<RunView>, StorageError> {
        let mut statement = self.connection.prepare(
            "SELECT r.id FROM runs r JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id
             WHERE a.workspace_id = ?1 AND r.withheld = 0
               AND (r.input LIKE ?2 ESCAPE '\\' OR r.result LIKE ?2 ESCAPE '\\')
             ORDER BY r.rowid DESC LIMIT ?3",
        )?;
        let ids = statement
            .query_map(
                params![workspace.to_string(), pattern(query), MAX_TASKS],
                |row| row.get::<_, String>(0),
            )?
            .collect::<Result<Vec<_>, _>>()?;
        ids.into_iter()
            .map(|id| {
                let mut run = self.run(parse_id(id)?)?;
                truncate(&mut run.input, EXCERPT_CHARS * 2);
                let result = run.result.take();
                run.result = result.map(|result| around(&result, query));
                Ok(run)
            })
            .collect()
    }
}
