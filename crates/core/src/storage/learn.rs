//! Learning jobs: the only background work that uses a model. One job per conversation, covering
//! every turn since the last one, published at most once.

use super::{
    Database, StorageError, Tx, freshness,
    learned_relations::{self, SOURCE_ELIGIBLE, Source, Suggestion, Usage},
    memory::{Note, checked, corrected, duplicate, evidence, load, normal, save},
    parse_id,
    policy::permission_of,
    recall::{LEXICAL_SCORE, terms},
    sources,
    trust::{self, Said},
};
use crate::tool::Tool;
use protocol::{
    AgentName, Author, LearningMode, LearningView, MemoryId, MemoryKind, MemoryStatus,
    ModelSettings, Permission, RunId, SessionId, Timestamp, Urgency, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};

const MAX_ATTEMPTS: u32 = 3;
const MAX_TRANSCRIPT: usize = 12_000;
const MAX_KNOWN: usize = 10;
const MIN_QUOTE_CHARS: usize = 8;
const DAILY_LIMIT: u64 = 20_000;
const DAY_MS: i64 = 86_400_000;
const PROMPT_BYTES: usize = 2_000;
const MAX_OUTPUT: u32 = 1024;

/// Everything one extraction reads, taken in one snapshot.
#[derive(Clone, Debug)]
pub struct LearnJob {
    pub session: SessionId,
    pub model: ModelSettings,
    /// The turns, as shown to the model.
    pub transcript: String,
    /// Notes the model may say are outdated, with the revision it saw.
    pub known: Vec<Known>,
    pub deterministic_only: bool,
    workspace: String,
    agent: String,
    done: i64,
    upto: i64,
    read: i64,
    /// What the user and tools said; a quote must come from here.
    sources: String,
    said: Vec<Said>,
    runs: Vec<(String, String)>,
    relation_sources: Vec<Source>,
    shared: bool,
    day: i64,
    reserved: u64,
    pub dream: Option<Dream>,
    part: Option<Part>,
    rest: Option<Part>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Part {
    message: i64,
    from: usize,
}

#[derive(Clone, Copy, Debug)]
pub struct Dream {
    pub(super) upto: i64,
    pub(super) deep: bool,
    pub(super) more: bool,
}

pub(super) fn today(now: Timestamp) -> i64 {
    now.0.div_euclid(DAY_MS)
}

pub(super) fn reserve(tx: &Tx<'_>, job: &mut LearnJob, day: i64) -> Result<bool, StorageError> {
    if !paid(&job.model) || job.deterministic_only || job.transcript.is_empty() {
        return Ok(true);
    }
    let known: usize = job.known.iter().map(|known| known.content.len()).sum();
    let input = (job.transcript.len() + known + PROMPT_BYTES).div_ceil(3) as u64;
    let need = input + u64::from(job.model.token_limits().1.min(MAX_OUTPUT));
    if used(tx, &job.workspace, day)?.saturating_add(need) > limit_of(tx, &job.workspace)? {
        return Ok(false);
    }
    tx.execute(
        "INSERT INTO learning_spend (workspace_id, day, tokens) VALUES (?1, ?2, ?3)
         ON CONFLICT (workspace_id, day) DO UPDATE SET tokens = tokens + excluded.tokens",
        params![job.workspace, day, signed(need)],
    )?;
    job.day = day;
    job.reserved = need;
    Ok(true)
}

fn known_notes(
    tx: &Tx<'_>,
    workspace: &str,
    agent: &str,
    shared: bool,
    sources: &str,
) -> Result<Vec<Known>, StorageError> {
    let Some(terms) = terms(sources) else {
        return Ok(Vec::new());
    };
    let mut statement = tx.prepare_cached(&format!(
        "WITH hits AS MATERIALIZED (SELECT rowid, {LEXICAL_SCORE} AS score FROM memory_text
                       WHERE memory_text MATCH ?1)
         SELECT m.id, m.revision, m.content FROM hits
         CROSS JOIN memory_revisions r ON r.seq = hits.rowid
         CROSS JOIN memories m ON m.id = r.memory_id AND m.revision = r.revision
         WHERE m.workspace_id = ?2 AND m.status = 'current'
           AND m.kind != 'experience'
           AND NOT EXISTS (SELECT 1 FROM knowledge_annotations ka WHERE ka.seq = r.seq)
           AND (m.agent_id = ?3 OR (m.agent_id IS NULL AND ?4))
         ORDER BY hits.score DESC, m.id LIMIT ?5",
    ))?;
    let known = statement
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
        .collect::<Result<Vec<_>, _>>()?;
    Ok(known)
}

pub(super) fn dream_job(
    tx: &Tx<'_>,
    workspace: String,
    agent: String,
    model: ModelSettings,
    transcript: String,
    runs: Vec<(String, String)>,
    dream: Dream,
) -> Result<LearnJob, StorageError> {
    let shared = permission_of(tx, &agent, Tool::SharedMemory.name())? == Permission::Allow;
    let session: String = tx.query_row(
        "SELECT id FROM sessions WHERE agent_id = ?1 ORDER BY rowid DESC LIMIT 1",
        [&agent],
        |row| row.get(0),
    )?;
    Ok(LearnJob {
        session: parse_id(session)?,
        model,
        known: known_notes(tx, &workspace, &agent, shared, &transcript)?,
        sources: transcript.clone(),
        transcript,
        deterministic_only: false,
        workspace,
        agent,
        done: 0,
        upto: dream.upto,
        read: freshness::log_position(tx)?,
        said: Vec::new(),
        runs,
        relation_sources: Vec::new(),
        shared,
        day: 0,
        reserved: 0,
        dream: Some(dream),
        part: None,
        rest: None,
    })
}

impl LearnJob {
    pub(crate) fn relation_sources(&self) -> &[Source] {
        &self.relation_sources
    }
}

#[derive(Clone, Debug)]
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

pub(super) fn model_of(
    connection: &Connection,
    workspace: &str,
    agent: &str,
) -> Result<Option<ModelSettings>, StorageError> {
    if let Some(own) = super::agents::own_model(connection, agent)? {
        return Ok(Some(own.settings));
    }
    workspace_model(connection, workspace)
}

fn workspace_model(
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

pub(super) fn mode(connection: &Connection, workspace: &str) -> Result<LearningMode, StorageError> {
    let chosen: Option<i64> = connection.query_row(
        "SELECT learning FROM workspaces WHERE id = ?1",
        [workspace],
        |row| row.get(0),
    )?;
    Ok(match chosen {
        None | Some(0) => LearningMode::Off,
        Some(1) => LearningMode::On,
        Some(2) => LearningMode::Manual,
        Some(_) => LearningMode::Auto,
    })
}

fn paid(model: &ModelSettings) -> bool {
    !model.is_local()
}

pub(super) fn allowed(mode: LearningMode, model: Option<&ModelSettings>) -> bool {
    match mode {
        LearningMode::Off => false,
        LearningMode::On | LearningMode::Manual => true,
        LearningMode::Auto => model.is_some_and(|model| {
            matches!(model, ModelSettings::OpenaiCompatible { .. }) && !paid(model)
        }),
    }
}

fn enabled(
    connection: &Connection,
    workspace: &str,
    model: Option<ModelSettings>,
) -> Result<bool, StorageError> {
    Ok(allowed(mode(connection, workspace)?, model.as_ref()))
}

fn signed(tokens: u64) -> i64 {
    i64::try_from(tokens).unwrap_or(i64::MAX)
}

fn unsigned(tokens: Option<i64>) -> Option<u64> {
    tokens.and_then(|tokens| u64::try_from(tokens).ok())
}

fn limit_of(connection: &Connection, workspace: &str) -> Result<u64, StorageError> {
    let chosen: Option<i64> = connection.query_row(
        "SELECT learning_limit FROM workspaces WHERE id = ?1",
        [workspace],
        |row| row.get(0),
    )?;
    Ok(unsigned(chosen).unwrap_or(DAILY_LIMIT))
}

fn used(connection: &Connection, workspace: &str, day: i64) -> Result<u64, StorageError> {
    let tokens = connection
        .query_row(
            "SELECT tokens FROM learning_spend WHERE workspace_id = ?1 AND day = ?2",
            params![workspace, day],
            |row| row.get(0),
        )
        .optional()?;
    Ok(unsigned(tokens).unwrap_or(0))
}

fn worth_learning(input: &str) -> bool {
    let input = input.trim();
    let question = input.ends_with('?') && !input.contains(['\n', '!']) && !input.contains(". ");
    input.split_whitespace().count() >= 4 && !question
}

/// Queues the finished turn, as part of accepting it.
pub(super) fn enqueue(tx: &Tx<'_>, run: RunId, session: SessionId) -> Result<(), StorageError> {
    let run = run.to_string();
    let found: (String, String, String, bool, bool) = tx.query_row(
        "SELECT a.workspace_id, a.id, r.input,
             r.withheld = 0,
             r.parent_run IS NULL AND NOT EXISTS (
                 SELECT 1 FROM tool_operations o JOIN tasks t ON t.id = o.task_id
                 WHERE t.run_id = r.id AND o.tool = 'remember' AND o.status = 'succeeded')
         FROM runs r JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
         WHERE r.id = ?1",
        [&run],
        |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        },
    )?;
    let (workspace, agent, input, eligible, model_job) = found;
    if !eligible
        || !enabled(tx, &workspace, model_of(tx, &workspace, &agent)?)?
        || super::graph::used(tx, super::parse_id(run.clone())?)?
    {
        return Ok(());
    }
    if !model_job || !worth_learning(&input) {
        let potential: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM session_messages WHERE run_id = ?1 AND superseded = 0
             AND role IN ('user','tool') AND (instr(lower(content), ' uses ') OR
                 instr(lower(content), ' depends on ') OR instr(lower(content), ' relies on ') OR
                 instr(lower(content), ' verifies with ') OR instr(lower(content), ' part of ') OR
                 instr(lower(content), ' connects to ') OR instr(lower(content), ' runs on ')))",
            [&run],
            |row| row.get(0),
        )?;
        if !potential {
            return Ok(());
        }
    }
    // The job starts after whatever came before it was ever queued.
    tx.execute(
        "INSERT INTO learn_jobs (session_id, upto_seq, done_seq)
         SELECT ?1, max(seq), coalesce((SELECT max(seq) FROM session_messages
                                        WHERE session_id = ?1 AND run_id != ?2 AND seq <
                                            (SELECT min(seq) FROM session_messages WHERE run_id = ?2)), 0)
         FROM session_messages WHERE session_id = ?1
         ON CONFLICT (session_id) DO UPDATE
             SET upto_seq = excluded.upto_seq, attempts = 0, error = NULL, requested = 0,
                 done_seq = min(done_seq,
                     coalesce((SELECT min(seq) - 1 FROM session_messages WHERE run_id = ?2), done_seq))",
        params![session.to_string(), run],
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
        let day = today(self.clock.now());
        let workspace = workspace.to_string();
        let model = workspace_model(&self.connection, &workspace)?;
        let mode = mode(&self.connection, &workspace)?;
        let jobs = "FROM learn_jobs j JOIN sessions s ON s.id = j.session_id
                    JOIN agents a ON a.id = s.agent_id WHERE a.workspace_id = ?2";
        let pending = self.connection.query_row(
            &format!("SELECT count(*) {jobs} AND {PENDING}"),
            params![MAX_ATTEMPTS, workspace],
            |row| row.get(0),
        )?;
        let dreamt: (u32, i64, bool, Option<i64>) = self.connection.query_row(
            "SELECT coalesce(sum(d.suggested), 0), coalesce(sum(d.tokens), 0),
                 coalesce(max(d.deep_seq IS NOT NULL), 0), max(d.at)
             FROM dreams d JOIN agents a ON a.id = d.agent_id WHERE a.workspace_id = ?1",
            [&workspace],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let review_first = self.connection.query_row(
            &format!(
                "SELECT EXISTS (SELECT 1 FROM agents a WHERE a.workspace_id = ?1 AND {} >= ?2)",
                super::dream::WAITING
            ),
            params![workspace, super::dream::MAX_WAITING_SUGGESTIONS],
            |row| row.get(0),
        )?;
        let agents = self
            .connection
            .prepare_cached(&format!(
                "SELECT DISTINCT a.name {jobs} AND {PENDING} ORDER BY a.name LIMIT 4"
            ))?
            .query_map(params![MAX_ATTEMPTS, workspace], |row| {
                row.get::<_, String>(0)
            })?
            .map(|name| {
                let name = name?;
                AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))
            })
            .collect::<Result<_, StorageError>>()?;
        let last_error = self
            .connection
            .query_row(
                &format!("SELECT j.error {jobs} AND j.error IS NOT NULL AND ?1 > 0 LIMIT 1"),
                params![MAX_ATTEMPTS, workspace],
                |row| row.get(0),
            )
            .optional()?;
        Ok(LearningView {
            last_dream: dreamt.3.map(Timestamp),
            dream_suggestions: dreamt.0,
            dream_tokens: unsigned(Some(dreamt.1)).unwrap_or(0),
            dreaming: dreamt.2,
            review_first,
            enabled: mode != LearningMode::Manual && allowed(mode, model.as_ref()),
            mode,
            hosted: model.as_ref().is_some_and(paid),
            daily_limit: limit_of(&self.connection, &workspace)?,
            used_today: used(&self.connection, &workspace, day)?,
            pending,
            agents,
            last_error,
            connection_proposals: self.connection.query_row(
                "SELECT count(*) FROM learned_connections p JOIN memories m ON m.id = p.memory_id
                 WHERE m.workspace_id = ?1 AND m.status = 'proposed'", [&workspace], |row| row.get(0),
            )?,
            last_usage: self.connection.query_row(
                &format!("SELECT j.usage {jobs} AND j.usage IS NOT NULL ORDER BY j.done_seq DESC LIMIT 1"),
                params![MAX_ATTEMPTS, workspace], |row| row.get::<_, String>(0),
            ).optional()?.map(|json| serde_json::from_str(&json)).transpose()?,
        })
    }

    /// Turning learning off also drops what was waiting.
    pub fn set_learning(
        &mut self,
        workspace: WorkspaceId,
        mode: Option<LearningMode>,
        limit: Option<u64>,
    ) -> Result<(), StorageError> {
        let workspace = workspace.to_string();
        self.write(|tx| {
            if let Some(mode) = mode {
                let stored = match mode {
                    LearningMode::Off => 0,
                    LearningMode::On => 1,
                    LearningMode::Manual => 2,
                    LearningMode::Auto => 3,
                };
                tx.execute(
                    "UPDATE workspaces SET learning = ?2 WHERE id = ?1",
                    params![workspace, stored],
                )?;
            }
            if let Some(limit) = limit {
                tx.execute(
                    "UPDATE workspaces SET learning_limit = ?2 WHERE id = ?1",
                    params![workspace, signed(limit)],
                )?;
            }
            if mode == Some(LearningMode::Off) {
                tx.execute(
                    "INSERT INTO dreams (agent_id, done_seq)
                     SELECT id, (SELECT coalesce(max(seq), 0) FROM memory_revisions)
                     FROM agents WHERE workspace_id = ?1
                     ON CONFLICT (agent_id) DO UPDATE
                         SET done_seq = excluded.done_seq, deep_seq = NULL, requested = 0",
                    [&workspace],
                )?;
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

    pub(crate) fn refund_learning(&mut self, job: &LearnJob) -> Result<(), StorageError> {
        if job.reserved == 0 {
            return Ok(());
        }
        self.write(|tx| {
            tx.execute(
                "UPDATE learning_spend SET tokens = max(0, tokens - ?3)
                 WHERE workspace_id = ?1 AND day = ?2",
                params![job.workspace, job.day, signed(job.reserved)],
            )?;
            Ok(())
        })
    }

    pub(crate) fn settle_learning(
        &mut self,
        job: &LearnJob,
        spent: u64,
    ) -> Result<(), StorageError> {
        if job.reserved == 0 || spent == 0 {
            return Ok(());
        }
        self.write(|tx| {
            tx.execute(
                "UPDATE learning_spend SET tokens = max(0, tokens - ?3 + ?4)
                 WHERE workspace_id = ?1 AND day = ?2",
                params![job.workspace, job.day, signed(job.reserved), signed(spent)],
            )?;
            Ok(())
        })
    }

    pub fn next_learn_job(&mut self) -> Result<Option<LearnJob>, StorageError> {
        let day = today(self.clock.now());
        let parts = self.learning.clone();
        self.write(|tx| {
            let waiting = tx
                .prepare_cached(&format!(
                    "SELECT j.session_id, j.done_seq, j.upto_seq, a.workspace_id, a.id, j.requested
                     FROM learn_jobs j JOIN sessions s ON s.id = j.session_id
                     JOIN agents a ON a.id = s.agent_id
                     WHERE {PENDING} ORDER BY j.requested DESC, j.rowid"
                ))?
                .query_map(params![MAX_ATTEMPTS], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)?,
                        row.get::<_, i64>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (session, done, upto, workspace, agent, requested) in waiting {
                let Some(model) = model_of(tx, &workspace, &agent)? else {
                    continue;
                };
                let mode = mode(tx, &workspace)?;
                if !allowed(mode, Some(&model)) || (mode == LearningMode::Manual && !requested) {
                    continue;
                }
                let session = parse_id(session)?;
                let part = parts.get(&session).copied();
                let mut job = gather(tx, session, (done, upto, part), workspace, agent, model)?;
                if !reserve(tx, &mut job, day)? {
                    continue;
                }
                return Ok(Some(job));
            }
            Ok(None)
        })
    }
}

fn gather(
    tx: &Tx<'_>,
    session: SessionId,
    (done, upto, part): (i64, i64, Option<Part>),
    workspace: String,
    agent: String,
    model: ModelSettings,
) -> Result<LearnJob, StorageError> {
    let mut statement = tx.prepare_cached(
                &format!("SELECT m.role, m.content, r.id, r.input, m.seq,
                    r.parent_run IS NULL AND NOT EXISTS (
                        SELECT 1 FROM tasks t JOIN tool_operations o ON o.task_id = t.id
                        WHERE t.run_id = r.id AND o.tool = 'remember' AND o.status = 'succeeded' AND NOT o.superseded),
                    ({SOURCE_ELIGIBLE}), json_extract(r.config_json, '$.model'), r.parent_run IS NULL, r.created_at
                 FROM session_messages m
                 JOIN runs r ON r.id = m.run_id
                 WHERE m.session_id = ?1 AND m.seq > ?2 AND m.seq <= ?3
                   AND r.status = 'completed' AND r.withheld = 0 AND m.superseded = 0
                   AND NOT EXISTS (SELECT 1 FROM evidence e JOIN memories n ON n.id = e.memory_id
                       WHERE e.run_id = r.id AND n.kind != 'experience'
                           AND (n.status = 'superseded' OR n.author = 'user'))
                 ORDER BY m.seq LIMIT 64"),
            )?;
    let mut rows = statement.query(params![session.to_string(), done, upto])?;
    let (mut transcript, mut sources) = (String::new(), String::new());
    let mut runs: Vec<(String, String)> = Vec::new();
    let mut excluded = std::collections::HashSet::new();
    let mut relation_sources = Vec::new();
    let mut said = Vec::new();
    let mut deterministic_only = true;
    let mut covered = None;
    let mut rest = None;
    let mut room = MAX_TRANSCRIPT;
    while let Some(row) = rows.next()? {
        let seq: i64 = row.get(4)?;
        let (role, content): (String, String) = (row.get(0)?, row.get(1)?);
        let run: String = row.get(2)?;
        if excluded.contains(&run) {
            covered = Some(seq);
            continue;
        }
        let from = part.filter(|part| part.message == seq);
        let left = &content[content.floor_char_boundary(from.map_or(0, |part| part.from))..];
        if left.len() > room && room < MAX_TRANSCRIPT {
            break;
        }
        if !runs.iter().any(|(id, _)| *id == run) {
            let told: Option<String> = row.get(7)?;
            let told: Option<ModelSettings> =
                told.map(|json| serde_json::from_str(&json)).transpose()?;
            let elsewhere = told.is_some_and(|told| told.place() != model.place());
            if elsewhere || super::graph::used(tx, super::parse_id(run.clone())?)? {
                excluded.insert(run);
                covered = Some(seq);
                continue;
            }
            let input: String = row.get(3)?;
            deterministic_only &= !row.get::<_, bool>(5)? || !worth_learning(&input);
            if row.get(8)? {
                said.push(Said {
                    text: input.clone(),
                    at: row.get(9)?,
                });
            }
            runs.push((run.clone(), input));
        }
        if left.is_empty() {
            covered = Some(seq);
            continue;
        }
        let shown = if left.len() > room {
            let fits = &left[..left.floor_char_boundary(room)];
            let end = fits.rfind('\n').or_else(|| fits.rfind(' '));
            &fits[..end.map_or(fits.len(), |end| end + 1)]
        } else {
            left
        };
        room -= shown.len();
        if role != "assistant" {
            sources.push_str(shown);
            sources.push('\n');
            if row.get::<_, bool>(6)? && shown.len() == content.len() {
                relation_sources.push(Source {
                    sequence: seq,
                    run,
                    text: shown.to_owned(),
                });
            }
        }
        transcript.push_str(&format!("{role}: {shown}\n"));
        if shown.len() < left.len() {
            covered = Some(seq - 1);
            rest = Some(Part {
                message: seq,
                from: content.len() - left.len() + shown.len(),
            });
            break;
        }
        covered = Some(seq);
    }
    drop(rows);
    drop(statement);
    let shared = permission_of(tx, &agent, Tool::SharedMemory.name())? == Permission::Allow;
    let known = known_notes(tx, &workspace, &agent, shared, &sources)?;
    Ok(LearnJob {
        session,
        model,
        transcript,
        known,
        deterministic_only,
        workspace,
        agent,
        done,
        upto: covered.unwrap_or(upto),
        read: freshness::log_position(tx)?,
        sources,
        said,
        runs,
        relation_sources,
        shared,
        day: 0,
        reserved: 0,
        dream: None,
        part,
        rest,
    })
}

impl Database {
    pub fn learn_failed(&mut self, job: &LearnJob, reason: &str) -> Result<(), StorageError> {
        self.learn_failed_with_usage(job, reason, None)
    }

    pub(crate) fn learn_failed_with_usage(
        &mut self,
        job: &LearnJob,
        reason: &str,
        usage: Option<&Usage>,
    ) -> Result<(), StorageError> {
        let session = job.session.to_string();
        self.write(|tx| {
            if let Some(dream) = job.dream {
                tx.execute(
                    "INSERT INTO dreams (agent_id, attempts, error) VALUES (?1, 1, ?2)
                     ON CONFLICT (agent_id) DO UPDATE SET attempts = attempts + 1, error = ?2",
                    params![job.agent, reason],
                )?;
                tx.execute(
                    "UPDATE dreams SET attempts = 0, done_seq = max(done_seq, ?2), deep_seq = NULL,
                         requested = 0 WHERE agent_id = ?1 AND attempts >= ?3",
                    params![job.agent, dream.upto, MAX_ATTEMPTS],
                )?;
                return Ok(());
            }
            tx.execute(
                "UPDATE learn_jobs SET attempts = attempts + 1, error = ?2, usage = coalesce(?4, usage)
                 WHERE session_id = ?1 AND done_seq = ?3",
                params![session, reason, job.done, usage.map(|usage| serde_json::to_string(&usage.with_connections(0))).transpose()?],
            )?;
            Ok(())
        })
    }

    /// Validates the proposals and writes them with the job's progress, all or nothing.
    #[cfg(test)]
    pub fn publish_learned(
        &mut self,
        job: &LearnJob,
        candidates: &[Candidate],
    ) -> Result<Published, StorageError> {
        self.publish_extraction(job, candidates, &[], None, None)
    }

    pub(crate) fn publish_extraction(
        &mut self,
        job: &LearnJob,
        candidates: &[Candidate],
        relations: &[Suggestion],
        usage: Option<&Usage>,
        error: Option<&str>,
    ) -> Result<Published, StorageError> {
        let session = job.session.to_string();
        if job.dream.is_none() && self.learning.get(&job.session) != job.part.as_ref() {
            return Ok(Published::Stale);
        }
        let published = self.write(|tx| {
            // Published already, switched off, or part of what was read has been forgotten.
            let done: i64 = match job.dream {
                Some(dream) => {
                    let (done, deep): (i64, Option<i64>) = tx
                        .query_row(
                            "SELECT done_seq, deep_seq FROM dreams WHERE agent_id = ?1",
                            [&job.agent],
                            |row| Ok((row.get(0)?, row.get(1)?)),
                        )
                        .optional()?
                        .unwrap_or((0, None));
                    let reached = if dream.deep { deep } else { Some(done) };
                    if reached.is_some_and(|reached| reached < dream.upto) {
                        job.done
                    } else {
                        -1
                    }
                }
                None => tx.query_row(
                    "SELECT done_seq FROM learn_jobs WHERE session_id = ?1",
                    [&session],
                    |row| row.get(0),
                )?,
            };
            let shared =
                permission_of(tx, &job.agent, Tool::SharedMemory.name())? == Permission::Allow;
            if done != job.done
                || !enabled(tx, &job.workspace, Some(job.model.clone()))?
                || shared != job.shared
                || model_of(tx, &job.workspace, &job.agent)?.as_ref() != Some(&job.model)
            {
                return Ok(Published::Stale);
            }
            for (run, _) in &job.runs {
                let usable: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM runs WHERE id = ?1 AND withheld = 0)",
                    [run],
                    |row| row.get(0),
                )?;
                if !usable {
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
            let proposed_connections = learned_relations::publish(
                tx,
                &job.workspace,
                &job.agent,
                job.session,
                &job.relation_sources,
                relations,
            )?;
            written += proposed_connections;
            if let Some(dream) = job.dream {
                tx.execute(
                    "INSERT INTO dreams (agent_id) VALUES (?1) ON CONFLICT DO NOTHING",
                    [&job.agent],
                )?;
                tx.execute(
                    "UPDATE dreams SET done_seq = max(done_seq, ?2),
                         deep_seq = CASE WHEN ?3 THEN ?2 ELSE deep_seq END,
                         requested = CASE WHEN ?3 OR ?8 THEN requested ELSE 0 END,
                         attempts = 0, error = ?4, at = ?5, suggested = ?6, tokens = ?7
                     WHERE agent_id = ?1",
                    params![
                        job.agent,
                        dream.upto,
                        dream.deep,
                        error,
                        tx.now().0,
                        signed(written as u64),
                        signed(usage.map_or(0, Usage::reported)),
                        dream.more
                    ],
                )?;
            } else {
                tx.execute(
                    "UPDATE learn_jobs SET done_seq = ?2, error = ?4, attempts = 0,
                         requested = CASE WHEN ?2 < upto_seq THEN requested ELSE 0 END,
                         usage = coalesce(?3, usage) WHERE session_id = ?1",
                    params![
                        session,
                        job.upto,
                        usage
                            .map(|usage| serde_json::to_string(
                                &usage.with_connections(proposed_connections)
                            ))
                            .transpose()?,
                        error
                    ],
                )?;
            }
            if error.is_none() {
                tx.execute(
                    "UPDATE learn_jobs SET error = NULL WHERE attempts >= ?2 AND session_id IN
                     (SELECT s.id FROM sessions s JOIN agents a ON a.id = s.agent_id
                      WHERE a.workspace_id = ?1)",
                    params![job.workspace, MAX_ATTEMPTS],
                )?;
            }
            Ok(Published::Done(written))
        })?;
        if job.dream.is_none() && published != Published::Stale {
            match job.rest {
                Some(rest) => self.learning.insert(job.session, rest),
                None => self.learning.remove(&job.session),
            };
        }
        Ok(published)
    }
}

fn publish(tx: &Tx<'_>, job: &LearnJob, candidate: &Candidate) -> Result<bool, StorageError> {
    if candidate
        .content
        .lines()
        .any(|line| line.starts_with("graph: ") || line.starts_with("graph-evidence: "))
    {
        return Ok(false);
    }
    let Ok((content, topics)) = checked(&candidate.content, &candidate.topics) else {
        return Ok(false);
    };
    let quote = normal(&candidate.quote);
    let quoted = quote.chars().count() >= MIN_QUOTE_CHARS && normal(&job.sources).contains(&quote);
    let dreamed = job.dream.is_some();
    if dreamed && !quoted {
        return Ok(false);
    }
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

    if trust::dismissed(tx, &job.workspace, &content, &job.said)? {
        return Ok(false);
    }
    let heard = !dreamed && trust::supported(&content, &job.said);

    let target = match candidate.replaces.and_then(|n| job.known.get(n)) {
        Some(known) => load(tx, &known.id)?.map(|found| (known.id.clone(), found)),
        None => None,
    };
    let mut note = Note {
        workspace: job.workspace.clone(),
        owner: Some(job.agent.clone()),
        kind: candidate.kind,
        urgency: Urgency::Knowledge,
        status: MemoryStatus::Proposed,
        content,
        topics,
        author: Author::Learned,
        replaces: None,
    };
    let target = match target {
        Some(target) => Some(target),
        None => corrected(tx, &note, "")?
            .into_iter()
            .find(|(_, old, _)| old.status == MemoryStatus::Current)
            .map(|(id, old, revision)| (id, (old, revision))),
    };
    let model = job.model.identity();
    // A quoted change to the agent's own ordinary note is applied; anything else only proposes.
    if let Some((id, (before, revision))) = &target
        && quoted
        && heard
        && before.owner.as_deref() == owner
        && before.author != Author::User
        && before.urgency == Urgency::Knowledge
    {
        let mut after = before.clone();
        after.content = note.content;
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
    if quoted && heard && target.is_none() {
        note.status = MemoryStatus::Current;
    }
    note.replaces = target.map(|(id, _)| id);
    save(tx, &id, None, &note, Some(&model), None)?;
    let origin = if dreamed {
        "suggested while dreaming"
    } else {
        ""
    };
    evidence(tx, &id, 1, run, origin, quote)?;
    if !heard {
        let read = job.runs.iter().map(|(id, _)| parse_id(id.clone()));
        super::origin::carry(tx, &id, &read.collect::<Result<Vec<_>, _>>()?)?;
    }
    if let Some(quote) = quote.filter(|_| !heard) {
        let runs: Vec<&str> = job.runs.iter().map(|(id, _)| id.as_str()).collect();
        sources::link(tx, &id, &runs, quote)?;
    }
    Ok(true)
}
