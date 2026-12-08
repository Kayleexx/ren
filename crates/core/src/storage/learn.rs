//! Learning jobs: the only background work that uses a model. One job per conversation, covering
//! every turn since the last one, published at most once.

use super::{
    Database, Execution, StorageError, Tx, freshness,
    memory::{Note, checked, duplicate, evidence, load, normal, save},
    parse_id,
    policy::permission_of,
    recall::terms,
};
use crate::tool::Tool;
use protocol::{
    Author, LearningView, MemoryId, MemoryKind, MemoryStatus, ModelSettings, Permission, SessionId,
    Urgency, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};

const MAX_ATTEMPTS: u32 = 3;
const MAX_TRANSCRIPT: usize = 12_000;
const MAX_KNOWN: usize = 10;
const MIN_QUOTE_CHARS: usize = 8;

/// Everything one extraction reads, taken in one snapshot.
#[derive(Debug)]
pub struct LearnJob {
    pub session: SessionId,
    pub model: ModelSettings,
    /// The turns, as shown to the model.
    pub transcript: String,
    /// Notes the model may say are outdated, with the revision it saw.
    pub known: Vec<Known>,
    workspace: String,
    agent: String,
    done: i64,
    upto: i64,
    read: i64,
    /// What the user and tools said; a quote must come from here.
    sources: String,
    runs: Vec<(String, String)>,
}

#[derive(Debug)]
pub struct Known {
    pub id: String,
    pub revision: u32,
    pub content: String,
}

/// What the model proposed.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub kind: MemoryKind,
    pub content: String,
    pub quote: String,
    pub topics: Vec<String>,
    /// Index into `LearnJob::known`.
    pub replaces: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Published {
    Done(usize),
    /// What was read has changed since; nothing was written.
    Stale,
}

fn model_of(
    connection: &Connection,
    workspace: &str,
) -> Result<Option<ModelSettings>, StorageError> {
    let json: Option<String> = connection
        .query_row(
            "SELECT model_json FROM workspace_models WHERE workspace_id = ?1
             ORDER BY version DESC LIMIT 1",
            [workspace],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json.map(|json| serde_json::from_str(&json)).transpose()?)
}

// Unless the user chose, only a real model on this machine learns by itself.
fn enabled(connection: &Connection, workspace: &str) -> Result<bool, StorageError> {
    let chosen: Option<bool> = connection.query_row(
        "SELECT learning FROM workspaces WHERE id = ?1",
        [workspace],
        |row| row.get(0),
    )?;
    if let Some(chosen) = chosen {
        return Ok(chosen);
    }
    Ok(model_of(connection, workspace)?.is_some_and(|model| {
        matches!(model, ModelSettings::OpenaiCompatible { .. }) && model.is_local()
    }))
}

fn worth_learning(input: &str) -> bool {
    let input = input.trim();
    let question = input.ends_with('?') && !input.contains(['\n', '!']) && !input.contains(". ");
    input.split_whitespace().count() >= 4 && !question
}

/// Queues the finished turn, as part of accepting it.
pub(super) fn enqueue(tx: &Tx<'_>, execution: &Execution) -> Result<(), StorageError> {
    let run = execution.run.to_string();
    let found: (String, String, bool) = tx.query_row(
        "SELECT a.workspace_id, r.input,
             r.parent_run IS NULL AND r.withheld = 0 AND NOT EXISTS (
                 SELECT 1 FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = r.id AND o.tool = 'remember' AND o.status = 'succeeded')
         FROM runs r JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
         WHERE r.id = ?1",
        [&run],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let (workspace, input, eligible) = found;
    if !eligible || !worth_learning(&input) || !enabled(tx, &workspace)? {
        return Ok(());
    }
    // The job starts after whatever came before it was ever queued.
    tx.execute(
        "INSERT INTO learn_jobs (session_id, upto_seq, done_seq)
         SELECT ?1, max(seq), coalesce((SELECT max(seq) FROM session_messages
                                        WHERE session_id = ?1 AND run_id != ?2), 0)
         FROM session_messages WHERE session_id = ?1
         ON CONFLICT (session_id) DO UPDATE
             SET upto_seq = excluded.upto_seq, attempts = 0, error = NULL",
        params![execution.session.to_string(), run],
    )?;
    Ok(())
}

const PENDING: &str = "j.upto_seq > j.done_seq AND j.attempts < ?1";

impl Database {
    /// Whether any run is waiting for or using the machine; learning yields to it.
    pub fn has_foreground(&self) -> Result<bool, StorageError> {
        Ok(self.connection.query_row(
            "SELECT EXISTS (SELECT 1 FROM runs WHERE status IN ('queued', 'running'))",
            [],
            |row| row.get(0),
        )?)
    }

    pub fn learning(&self, workspace: WorkspaceId) -> Result<LearningView, StorageError> {
        let workspace = workspace.to_string();
        let jobs = "FROM learn_jobs j JOIN sessions s ON s.id = j.session_id
                    JOIN agents a ON a.id = s.agent_id WHERE a.workspace_id = ?2";
        let pending = self.connection.query_row(
            &format!("SELECT count(*) {jobs} AND {PENDING}"),
            params![MAX_ATTEMPTS, workspace],
            |row| row.get(0),
        )?;
        let last_error = self
            .connection
            .query_row(
                &format!("SELECT j.error {jobs} AND j.error IS NOT NULL AND ?1 > 0 LIMIT 1"),
                params![MAX_ATTEMPTS, workspace],
                |row| row.get(0),
            )
            .optional()?;
        Ok(LearningView {
            enabled: enabled(&self.connection, &workspace)?,
            pending,
            last_error,
        })
    }

    /// Turning learning off also drops what was waiting.
    pub fn set_learning(&mut self, workspace: WorkspaceId, on: bool) -> Result<(), StorageError> {
        let workspace = workspace.to_string();
        self.write(|tx| {
            tx.execute(
                "UPDATE workspaces SET learning = ?2 WHERE id = ?1",
                params![workspace, on],
            )?;
            if !on {
                tx.execute(
                    "UPDATE learn_jobs SET done_seq = upto_seq WHERE session_id IN
                     (SELECT s.id FROM sessions s JOIN agents a ON a.id = s.agent_id
                      WHERE a.workspace_id = ?1)",
                    [&workspace],
                )?;
            }
            Ok(())
        })
    }

    /// The oldest waiting job with everything it reads.
    pub fn next_learn_job(&mut self) -> Result<Option<LearnJob>, StorageError> {
        self.write(|tx| {
            let found: Option<(String, i64, i64, String, String)> = tx
                .query_row(
                    &format!(
                        "SELECT j.session_id, j.done_seq, j.upto_seq, a.workspace_id, a.id
                         FROM learn_jobs j JOIN sessions s ON s.id = j.session_id
                         JOIN agents a ON a.id = s.agent_id
                         WHERE {PENDING} ORDER BY j.rowid LIMIT 1"
                    ),
                    [MAX_ATTEMPTS],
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
            let Some((session, done, upto, workspace, agent)) = found else {
                return Ok(None);
            };
            let Some(model) = model_of(tx, &workspace)? else {
                return Ok(None);
            };
            let mut statement = tx.prepare_cached(
                "SELECT m.role, m.content, r.id, r.input FROM session_messages m
                 JOIN runs r ON r.id = m.run_id
                 WHERE m.session_id = ?1 AND m.seq > ?2 AND m.seq <= ?3
                   AND r.status = 'completed' AND r.withheld = 0 AND m.superseded = 0
                 ORDER BY m.seq",
            )?;
            let mut rows = statement.query(params![session, done, upto])?;
            let (mut transcript, mut sources) = (String::new(), String::new());
            let mut runs: Vec<(String, String)> = Vec::new();
            while let Some(row) = rows.next()? {
                let (role, content): (String, String) = (row.get(0)?, row.get(1)?);
                let run: String = row.get(2)?;
                if !runs.iter().any(|(id, _)| *id == run) {
                    runs.push((run, row.get(3)?));
                }
                if content.is_empty() {
                    continue;
                }
                let room = MAX_TRANSCRIPT.saturating_sub(transcript.len());
                let part = &content[..content.floor_char_boundary(room.min(4000))];
                if role != "assistant" {
                    sources.push_str(part);
                    sources.push('\n');
                }
                transcript.push_str(&format!("{role}: {part}\n"));
            }
            drop(rows);
            drop(statement);
            let shared = permission_of(tx, &agent, Tool::SharedMemory.name())? == Permission::Allow;
            let known = match terms(&sources) {
                Some(terms) => {
                    let mut statement = tx.prepare_cached(
                        "WITH hits AS MATERIALIZED (SELECT rowid, bm25(memory_text) AS score FROM memory_text
                                       WHERE memory_text MATCH ?1)
                         SELECT m.id, m.revision, m.content FROM hits
                         CROSS JOIN memory_revisions r ON r.seq = hits.rowid
                         CROSS JOIN memories m ON m.id = r.memory_id AND m.revision = r.revision
                         WHERE m.workspace_id = ?2 AND m.status = 'current'
                           AND m.kind != 'experience'
                           AND (m.agent_id = ?3 OR (m.agent_id IS NULL AND ?4))
                         ORDER BY hits.score, m.id LIMIT ?5",
                    )?;
                    statement
                        .query_map(
                            params![terms, workspace, agent, shared, MAX_KNOWN as i64],
                            |row| {
                                Ok(Known {
                                    id: row.get(0)?,
                                    revision: row.get(1)?,
                                    content: row.get(2)?,
                                })
                            },
                        )?
                        .collect::<Result<Vec<_>, _>>()?
                }
                None => Vec::new(),
            };
            Ok(Some(LearnJob {
                session: parse_id(session)?,
                model,
                transcript,
                known,
                workspace,
                agent,
                done,
                upto,
                read: freshness::log_position(tx)?,
                sources,
                runs,
            }))
        })
    }

    pub fn learn_failed(&mut self, job: &LearnJob, reason: &str) -> Result<(), StorageError> {
        let session = job.session.to_string();
        self.write(|tx| {
            tx.execute(
                "UPDATE learn_jobs SET attempts = attempts + 1, error = ?2 WHERE session_id = ?1",
                params![session, reason],
            )?;
            Ok(())
        })
    }

    /// Validates the proposals and writes them with the job's progress, all or nothing.
    pub fn publish_learned(
        &mut self,
        job: &LearnJob,
        candidates: &[Candidate],
    ) -> Result<Published, StorageError> {
        let session = job.session.to_string();
        self.write(|tx| {
            // Published already, switched off, or part of what was read has been forgotten.
            let done: i64 = tx.query_row(
                "SELECT done_seq FROM learn_jobs WHERE session_id = ?1",
                [&session],
                |row| row.get(0),
            )?;
            if done != job.done || !enabled(tx, &job.workspace)? {
                return Ok(Published::Stale);
            }
            for (run, _) in &job.runs {
                let withheld: bool =
                    tx.query_row("SELECT withheld FROM runs WHERE id = ?1", [run], |row| {
                        row.get(0)
                    })?;
                if withheld {
                    return Ok(Published::Stale);
                }
            }
            for candidate in candidates {
                let Some(known) = candidate.replaces.and_then(|n| job.known.get(n)) else {
                    continue;
                };
                let current = load(tx, &known.id)?.is_some_and(|(note, revision)| {
                    note.status == MemoryStatus::Current && revision == known.revision
                });
                if !current {
                    return Ok(Published::Stale);
                }
            }
            if !freshness::changes(tx, &job.workspace, &job.agent, None, job.read)?.is_empty() {
                return Ok(Published::Stale);
            }
            let mut written = 0;
            for candidate in candidates {
                written += usize::from(publish(tx, job, candidate)?);
            }
            tx.execute(
                "UPDATE learn_jobs SET done_seq = ?2, error = NULL WHERE session_id = ?1",
                params![session, job.upto],
            )?;
            Ok(Published::Done(written))
        })
    }
}

fn publish(tx: &Tx<'_>, job: &LearnJob, candidate: &Candidate) -> Result<bool, StorageError> {
    let Ok((content, topics)) = checked(&candidate.content, &candidate.topics) else {
        return Ok(false);
    };
    let quote = normal(&candidate.quote);
    let quoted = quote.chars().count() >= MIN_QUOTE_CHARS && normal(&job.sources).contains(&quote);
    // The turn that said it when the quote is from a request, else the latest one.
    let run = job
        .runs
        .iter()
        .find(|(_, said)| quoted && normal(said).contains(&quote))
        .or(job.runs.last())
        .map(|(id, _)| id.as_str());
    let quote = quoted.then(|| candidate.quote.trim());

    let owner = Some(job.agent.as_str());
    let existing = match duplicate(tx, &job.workspace, owner, &content)? {
        Some(id) => Some(id),
        None => duplicate(tx, &job.workspace, None, &content)?,
    };
    if let Some(id) = existing {
        let revision = load(tx, &id)?.map_or(1, |(_, revision)| revision);
        evidence(tx, &id, revision, run, "", quote)?;
        return Ok(false);
    }

    let target = match candidate.replaces.and_then(|n| job.known.get(n)) {
        Some(known) => load(tx, &known.id)?.map(|found| (known.id.clone(), found)),
        None => None,
    };
    let model = job.model.identity();
    // A quoted change to the agent's own ordinary note is applied; anything else only proposes.
    if let Some((id, (before, revision))) = &target
        && quoted
        && before.owner.as_deref() == owner
        && before.author != Author::User
        && before.urgency == Urgency::Knowledge
    {
        let mut after = before.clone();
        after.content = content;
        after.author = Author::Learned;
        let (next, _) = save(
            tx,
            id,
            Some((before, *revision)),
            &after,
            Some(&model),
            None,
        )?;
        evidence(tx, id, next, run, "", quote)?;
        return Ok(true);
    }
    let id = MemoryId::new(tx.new_id()).to_string();
    let note = Note {
        workspace: job.workspace.clone(),
        owner: Some(job.agent.clone()),
        kind: candidate.kind,
        urgency: Urgency::Knowledge,
        status: if quoted && target.is_none() {
            MemoryStatus::Current
        } else {
            MemoryStatus::Proposed
        },
        content,
        topics,
        author: Author::Learned,
        replaces: target.map(|(id, _)| id),
    };
    save(tx, &id, None, &note, Some(&model), None)?;
    evidence(tx, &id, 1, run, "", quote)?;
    Ok(true)
}
