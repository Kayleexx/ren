//! What the user sees of remembered notes. The user owns every scope, so nothing is hidden.

use super::{
    Database, StorageError,
    memory::{invalid, words},
    parse_id,
    recall::{LEXICAL_SCORE, terms},
};
use protocol::{
    AgentName, Author, EvidenceView, MemoryChange, MemoryDetail, MemoryId, MemoryKind,
    MemoryStatus, MemoryView, RevisionView, Timestamp, Urgency, UseView, WorkspaceId,
};
use rusqlite::{Row, params};

const MAX_LISTED: u32 = 200;
const MAX_RELATED: u32 = 20;

const COLUMNS: &str = "m.id, m.revision, m.kind, m.urgency, m.status, a.name, m.content,
    m.topics, m.author, m.updated_at, m.replaces, m.stale";

struct Raw {
    id: String,
    revision: u32,
    kind: String,
    urgency: String,
    status: String,
    owner: Option<String>,
    content: String,
    topics: String,
    author: String,
    updated_at: i64,
    replaces: Option<String>,
    stale: bool,
}

fn raw(row: &Row<'_>) -> rusqlite::Result<Raw> {
    Ok(Raw {
        id: row.get(0)?,
        revision: row.get(1)?,
        kind: row.get(2)?,
        urgency: row.get(3)?,
        status: row.get(4)?,
        owner: row.get(5)?,
        content: row.get(6)?,
        topics: row.get(7)?,
        author: row.get(8)?,
        updated_at: row.get(9)?,
        replaces: row.get(10)?,
        stale: row.get(11)?,
    })
}

fn name(text: Option<String>) -> Result<Option<AgentName>, StorageError> {
    text.map(|text| AgentName::try_from(text.clone()).map_err(|_| StorageError::Value(text)))
        .transpose()
}

impl Raw {
    fn view(self) -> Result<MemoryView, StorageError> {
        let Self {
            kind,
            urgency,
            status,
            author,
            ..
        } = self;
        Ok(MemoryView {
            id: parse_id(self.id)?,
            revision: self.revision,
            kind: MemoryKind::parse(&kind).ok_or(StorageError::Value(kind))?,
            urgency: Urgency::parse(&urgency).ok_or(StorageError::Value(urgency))?,
            status: MemoryStatus::parse(&status).ok_or(StorageError::Value(status))?,
            owner: name(self.owner)?,
            content: self.content,
            topics: words(&self.topics),
            author: Author::parse(&author).ok_or(StorageError::Value(author))?,
            updated_at: Timestamp(self.updated_at),
            replaces: self.replaces.map(parse_id).transpose()?,
            stale: self.stale,
        })
    }
}

impl Database {
    pub(super) fn memory_view(&self, id: &str) -> Result<MemoryView, StorageError> {
        let query = format!(
            "SELECT {COLUMNS} FROM memories m LEFT JOIN agents a ON a.id = m.agent_id
             WHERE m.id = ?1"
        );
        self.connection.query_row(&query, [id], raw)?.view()
    }

    /// Live notes, proposals first. With `history`, replaced text is searched and listed too.
    pub fn memories(
        &self,
        workspace: WorkspaceId,
        query: Option<&str>,
        history: bool,
        limit: u32,
    ) -> Result<Vec<MemoryView>, StorageError> {
        let limit = limit.min(MAX_LISTED);
        let statuses = if history {
            "m.status != 'forgotten'"
        } else {
            "m.status IN ('current', 'proposed')"
        };
        let found = match query.map(str::trim).filter(|q| !q.is_empty()) {
            Some(query) => {
                let Some(terms) = terms(query) else {
                    return Ok(Vec::new());
                };
                let revision = if history {
                    ""
                } else {
                    "AND r.revision = m.revision"
                };
                let sql = format!(
                    "WITH hits AS MATERIALIZED (SELECT rowid, {LEXICAL_SCORE} AS score FROM memory_text
                                   WHERE memory_text MATCH ?2
                                   UNION ALL SELECT seq, 0 FROM knowledge_annotations
                                   WHERE instr(subject_alias || ' ' || predicate || ' ' || object_alias,
                                               ?4) > 0)
                     SELECT {COLUMNS} FROM hits
                     CROSS JOIN memory_revisions r ON r.seq = hits.rowid
                     CROSS JOIN memories m ON m.id = r.memory_id {revision}
                     LEFT JOIN agents a ON a.id = m.agent_id
                     WHERE m.workspace_id = ?1 AND {statuses}
                     GROUP BY m.id ORDER BY max(hits.score) DESC, m.updated_at DESC, m.id DESC LIMIT ?3"
                );
                let mut statement = self.connection.prepare(&sql)?;
                statement
                    .query_map(
                        params![workspace.to_string(), terms, limit, query.to_lowercase()],
                        raw,
                    )?
                    .collect::<Result<Vec<_>, _>>()?
            }
            None => {
                let sql = format!(
                    "SELECT {COLUMNS} FROM memories m LEFT JOIN agents a ON a.id = m.agent_id
                     WHERE m.workspace_id = ?1 AND {statuses}
                     ORDER BY m.status != 'proposed', m.kind = 'experience',
                              m.urgency != 'rule', m.urgency != 'decision', m.updated_at DESC,
                              m.id DESC
                     LIMIT ?2"
                );
                let mut statement = self.connection.prepare(&sql)?;
                statement
                    .query_map(params![workspace.to_string(), limit], raw)?
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        found.into_iter().map(Raw::view).collect()
    }

    pub fn memory(
        &self,
        workspace: WorkspaceId,
        memory: MemoryId,
    ) -> Result<MemoryDetail, StorageError> {
        let id = memory.to_string();
        let listed: bool = self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM memories WHERE id = ?1 AND workspace_id = ?2
                            AND status != 'forgotten')",
            [&id, &workspace.to_string()],
            |row| row.get(0),
        )?;
        if !listed {
            return Err(invalid("no such note"));
        }
        let revisions = self
            .revisions(
                "r.memory_id = ?1 ORDER BY r.revision DESC LIMIT ?2",
                &id,
                MAX_RELATED,
            )?
            .into_iter()
            .map(|change| change.revision)
            .collect();
        let mut statement = self.connection.prepare(
            "SELECT e.revision, e.run_id, coalesce(nullif(e.source, ''), r.input, ''), e.quote,
                    e.observed_at
             FROM evidence e LEFT JOIN runs r ON r.id = e.run_id AND r.withheld = 0
             WHERE e.memory_id = ?1 ORDER BY e.observed_at DESC LIMIT ?2",
        )?;
        let mut evidence = statement
            .query_map(params![id, MAX_RELATED], |row| {
                Ok((
                    row.get::<_, u32>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(revision, run, source, quote, at)| {
                Ok(EvidenceView {
                    revision,
                    run: run.map(parse_id).transpose()?,
                    source,
                    quote,
                    observed_at: Timestamp(at),
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        let files = self
            .connection
            .prepare(
                "SELECT DISTINCT json_extract(s.arguments, '$.path'), m.updated_at
                 FROM note_sources s JOIN memories m ON m.id = s.memory_id
                 WHERE s.memory_id = ?1 LIMIT ?2",
            )?
            .query_map(params![id, MAX_RELATED], |row| {
                Ok(EvidenceView {
                    revision: 0,
                    run: None,
                    source: format!("read from {}", row.get::<_, String>(0)?),
                    quote: None,
                    observed_at: Timestamp(row.get(1)?),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        evidence.splice(0..0, files);
        let mut statement = self.connection.prepare(
            "SELECT r.id, a.name, r.input,
                 (SELECT count(*) FROM repairs p WHERE p.run_id = r.id
                     AND instr(p.changed, '\"mem:' || ?1 || '\"') > 0)
             FROM run_dependencies d
             JOIN runs r ON r.id = d.run_id JOIN sessions s ON s.id = r.session_id
             JOIN agents a ON a.id = s.agent_id
             WHERE d.key = 'mem:' || ?1 ORDER BY r.created_at DESC, r.id DESC LIMIT ?2",
        )?;
        let used_by = statement
            .query_map(params![id, MAX_RELATED], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, u32>(3)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|(run, agent, input, refreshed)| {
                Ok(UseView {
                    run: parse_id(run)?,
                    agent: AgentName::try_from(agent.clone())
                        .map_err(|_| StorageError::Value(agent))?,
                    input,
                    refreshed,
                })
            })
            .collect::<Result<Vec<_>, StorageError>>()?;
        Ok(MemoryDetail {
            memory: self.memory_view(&id)?,
            revisions,
            evidence,
            used_by,
        })
    }

    /// The latest changes to facts and methods, each with the text it replaced.
    pub fn memory_timeline(
        &self,
        workspace: WorkspaceId,
        limit: u32,
    ) -> Result<Vec<MemoryChange>, StorageError> {
        self.revisions(
            // A forgotten note keeps one line saying so; its earlier text is gone.
            "m.workspace_id = ?1 AND m.kind != 'experience'
             AND (m.status != 'forgotten' OR r.revision = m.revision)
             ORDER BY r.seq DESC LIMIT ?2",
            &workspace.to_string(),
            limit.min(MAX_LISTED),
        )
    }

    fn revisions(
        &self,
        filter: &str,
        value: &str,
        limit: u32,
    ) -> Result<Vec<MemoryChange>, StorageError> {
        let sql = format!(
            "SELECT m.id, m.status, m.kind, p.content, r.revision, r.content, r.urgency, a.name,
                    r.topics, r.author, r.recorded_at
             FROM memory_revisions r JOIN memories m ON m.id = r.memory_id
             LEFT JOIN memory_revisions p
                    ON p.memory_id = r.memory_id AND p.revision = r.revision - 1
             LEFT JOIN agents a ON a.id = r.agent_id
             WHERE {filter}"
        );
        let mut statement = self.connection.prepare(&sql)?;
        let rows = statement
            .query_map(params![value, limit], |row| {
                Ok((
                    (
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                    ),
                    (
                        row.get::<_, u32>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, String>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, i64>(10)?,
                    ),
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.into_iter()
            .map(|((id, status, kind, previous), revision)| {
                let (number, content, urgency, owner, topics, author, at) = revision;
                Ok(MemoryChange {
                    memory: parse_id(id)?,
                    status: MemoryStatus::parse(&status).ok_or(StorageError::Value(status))?,
                    kind: MemoryKind::parse(&kind).ok_or(StorageError::Value(kind))?,
                    previous,
                    revision: RevisionView {
                        revision: number,
                        content,
                        urgency: Urgency::parse(&urgency).ok_or(StorageError::Value(urgency))?,
                        owner: name(owner)?,
                        topics: words(&topics),
                        author: Author::parse(&author).ok_or(StorageError::Value(author))?,
                        recorded_at: Timestamp(at),
                    },
                })
            })
            .collect()
    }
}
