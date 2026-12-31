//! The one write path for remembered notes, and what the user can do with them.
//!
//! A note's head, its immutable revision, the search index, the revisions readers depend on and
//! the event are written together, so a crash can never leave them disagreeing.

use super::{
    Database, StorageError, Tx, graph, notice, parse_id,
    policy::enforce_in,
    recall::{LEXICAL_SCORE, terms},
    trust,
};
use crate::tool::evidence::Observation;
use protocol::{
    AgentName, Author, ErrorKind, EventKind, MAX_MEMORY_CHARS, MAX_TOPICS, MemoryDraft, MemoryEdit,
    MemoryId, MemoryKind, MemoryStatus, MemoryView, RequestId, RunId, Urgency, WorkspaceId,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::{BTreeSet, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Note {
    pub workspace: String,
    /// The agent id it is private to; `None` is shared with the project.
    pub owner: Option<String>,
    pub kind: MemoryKind,
    pub urgency: Urgency,
    pub status: MemoryStatus,
    pub content: String,
    pub topics: Vec<String>,
    pub author: Author,
    pub replaces: Option<String>,
}

pub(super) fn private_scope(agent: &str) -> String {
    format!("a:{agent}")
}

pub(super) fn shared_scope(workspace: &str) -> String {
    format!("w:{workspace}")
}

pub(super) fn normal(text: &str) -> String {
    let words: Vec<&str> = text
        .split_whitespace()
        .filter(|word| !matches!(*word, "a" | "an" | "the" | "A" | "An" | "The"))
        .map(|word| word.trim_end_matches(['.', '!', ';', ',']))
        .collect();
    words.join(" ").to_lowercase()
}

pub(super) fn invalid(message: impl Into<String>) -> StorageError {
    StorageError::rejected(ErrorKind::InvalidInput, message)
}

pub(super) fn checked(
    content: &str,
    topics: &[String],
) -> Result<(String, Vec<String>), StorageError> {
    let content = content.trim();
    if content.is_empty() || content.chars().count() > MAX_MEMORY_CHARS {
        return Err(invalid(format!(
            "a note needs 1 to {MAX_MEMORY_CHARS} characters"
        )));
    }
    let topics = topics
        .iter()
        .map(|text| protocol::topic(text).ok_or_else(|| invalid(format!("bad topic `{text}`"))))
        .collect::<Result<BTreeSet<_>, _>>()?;
    if topics.len() > MAX_TOPICS {
        return Err(invalid(format!("at most {MAX_TOPICS} topics")));
    }
    Ok((content.to_owned(), topics.into_iter().collect()))
}

// Every revision a reader of this note could have depended on.
fn read_keys(note: &Note, keys: &mut BTreeSet<String>) {
    if note.status != MemoryStatus::Current {
        return;
    }
    let scope = match &note.owner {
        Some(agent) => private_scope(agent),
        None => shared_scope(&note.workspace),
    };
    keys.insert(format!("scope:{scope}"));
    if note.topics.is_empty() {
        keys.insert(format!("unclassified:{scope}"));
    }
    for topic in &note.topics {
        keys.insert(format!("topic:{scope}:{topic}"));
    }
    if note.urgency == Urgency::Rule {
        keys.insert(format!("rules:{scope}"));
    }
}

pub(super) fn touched(tx: &Tx<'_>, id: &str) -> Result<(), StorageError> {
    let Some((note, _)) = load(tx, id)? else {
        return Ok(());
    };
    let mut keys = BTreeSet::from([format!("mem:{id}")]);
    read_keys(&note, &mut keys);
    for key in keys {
        notice::advance(tx, &key)?;
    }
    tx.event(EventKind::MemoryChanged {
        memory: parse_id(id.to_owned())?,
    })?;
    Ok(())
}

/// Writes the next revision of a note and returns the unfinished runs that relied on what moved.
pub(super) fn save(
    tx: &Tx<'_>,
    id: &str,
    previous: Option<(&Note, u32)>,
    note: &Note,
    method: Option<&str>,
    request: Option<RequestId>,
) -> Result<(u32, Vec<RunId>), StorageError> {
    save_observed(tx, id, previous, note, method, request, None)
}

fn save_observed(
    tx: &Tx<'_>,
    id: &str,
    previous: Option<(&Note, u32)>,
    note: &Note,
    method: Option<&str>,
    request: Option<RequestId>,
    observation: Option<&Observation>,
) -> Result<(u32, Vec<RunId>), StorageError> {
    let masked;
    let note = match note.author {
        Author::User => note,
        _ => {
            masked = Note {
                content: crate::tool::hidden(&note.content),
                ..note.clone()
            };
            &masked
        }
    };
    let revision = previous.map_or(1, |(_, revision)| revision + 1);
    let now = tx.now().0;
    let topics = note.topics.join(" ");
    let values = params![
        id,
        note.workspace,
        note.owner,
        note.kind.as_str(),
        note.urgency.as_str(),
        note.status.as_str(),
        revision,
        note.content,
        normal(&note.content),
        topics,
        note.author.as_str(),
        note.replaces,
        now
    ];
    if previous.is_none() {
        tx.execute(
            "INSERT INTO memories (id, workspace_id, agent_id, kind, urgency, status, revision,
                 content, normal, topics, author, replaces, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            values,
        )?;
        if let Some(request) = request {
            tx.execute(
                "UPDATE memories SET request_id = ?2 WHERE id = ?1",
                params![id, request.to_string()],
            )?;
        }
    } else {
        if previous.is_some_and(|(before, _)| before.content != note.content) {
            tx.execute("DELETE FROM note_sources WHERE memory_id = ?1", [id])?;
            tx.execute("UPDATE memories SET stale = 0 WHERE id = ?1", [id])?;
        }
        tx.execute(
            "UPDATE memories SET workspace_id = ?2, agent_id = ?3, kind = ?4, urgency = ?5,
                 status = ?6, revision = ?7, content = ?8, normal = ?9, topics = ?10,
                 author = ?11, replaces = ?12, updated_at = ?13
             WHERE id = ?1",
            values,
        )?;
    }
    tx.execute(
        "INSERT INTO memory_revisions (memory_id, revision, agent_id, urgency, content, topics,
             author, method, recorded_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            revision,
            note.owner,
            note.urgency.as_str(),
            note.content,
            topics,
            note.author.as_str(),
            method,
            now
        ],
    )?;
    let seq = tx.last_insert_rowid();
    let annotated = graph::record(tx, seq, note, observation)?;
    let lexical = if annotated {
        graph::plain(&note.content)
    } else {
        note.content.clone()
    };
    tx.execute(
        "INSERT INTO memory_text (rowid, content) VALUES (?1, ?2)",
        params![seq, lexical],
    )?;
    if let Some(observation) = observation {
        tx.execute(
            "INSERT INTO evidence VALUES (?1, ?2, NULL, ?3, NULL, ?4)",
            params![
                id,
                revision,
                format!("{} · sha256 {}", observation.locator, observation.digest),
                observation.at.0
            ],
        )?;
    }
    let mut keys = BTreeSet::new();
    if let Some((previous, _)) = previous {
        read_keys(previous, &mut keys);
        keys.insert(format!("mem:{id}"));
    }
    read_keys(note, &mut keys);
    if annotated || previous.is_some_and(|(before, _)| before.content.contains("graph: ")) {
        keys.extend(graph::changed_keys(tx, id, revision)?);
    }
    let mut affected = Vec::new();
    for key in keys {
        for run in notice::advance(tx, &key)? {
            if !affected.contains(&run) {
                affected.push(run);
            }
        }
    }
    tx.event(EventKind::MemoryChanged {
        memory: parse_id(id.to_owned())?,
    })?;
    Ok((revision, affected))
}

pub(super) fn demote_discarded(
    tx: &Tx<'_>,
    run: RunId,
    keep_surviving: bool,
) -> Result<(), StorageError> {
    let kept = tx
        .prepare_cached(
            "SELECT json_extract(o.arguments_json, '$.content') FROM tool_operations o
             JOIN tasks t ON t.id = o.task_id
             WHERE t.run_id = ?1 AND o.tool = 'remember' AND o.superseded = 0 AND ?2",
        )?
        .query_map(params![run.to_string(), keep_surviving], |row| {
            row.get::<_, Option<String>>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let kept: BTreeSet<String> = kept.iter().flatten().map(|text| normal(text)).collect();
    let written = tx
        .prepare_cached(
            "WITH RECURSIVE gone(id) AS (
                 SELECT r.id FROM runs r JOIN tool_operations o ON o.id = r.parent_operation
                 WHERE r.parent_run = ?1 AND o.superseded = 1
                 UNION SELECT r.id FROM runs r JOIN gone ON r.parent_run = gone.id)
             SELECT DISTINCT m.id, e.run_id = ?1 FROM memories m
             JOIN evidence e ON e.memory_id = m.id AND e.revision = 1
             WHERE (e.run_id = ?1 OR e.run_id IN gone)
               AND m.author = 'agent' AND m.status = 'current' AND m.revision = 1
               AND NOT EXISTS (SELECT 1 FROM evidence other WHERE other.memory_id = m.id
                   AND other.run_id IS NOT e.run_id)",
        )?
        .query_map([run.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, own) in written {
        let Some((note, revision)) = load(tx, &id)? else {
            continue;
        };
        if own && kept.contains(&normal(&note.content)) {
            continue;
        }
        let mut doubted = note.clone();
        doubted.status = MemoryStatus::Proposed;
        save(tx, &id, Some((&note, revision)), &doubted, None, None)?;
    }
    Ok(())
}

pub(super) fn evidence(
    tx: &Tx<'_>,
    id: &str,
    revision: u32,
    run: Option<&str>,
    source: &str,
    quote: Option<&str>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO evidence VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![id, revision, run, source, quote, tx.now().0],
    )?;
    Ok(())
}

pub(super) fn load(connection: &Connection, id: &str) -> Result<Option<(Note, u32)>, StorageError> {
    let row = connection
        .query_row(
            "SELECT workspace_id, agent_id, kind, urgency, status, content, topics, author,
                    replaces, revision FROM memories WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, String>(7)?,
                    row.get::<_, Option<String>>(8)?,
                    row.get::<_, u32>(9)?,
                ))
            },
        )
        .optional()?;
    let Some((
        workspace,
        owner,
        kind,
        urgency,
        status,
        content,
        topics,
        author,
        replaces,
        revision,
    )) = row
    else {
        return Ok(None);
    };
    let note = Note {
        workspace,
        owner,
        kind: MemoryKind::parse(&kind).ok_or(StorageError::Value(kind))?,
        urgency: Urgency::parse(&urgency).ok_or(StorageError::Value(urgency))?,
        status: MemoryStatus::parse(&status).ok_or(StorageError::Value(status))?,
        content,
        topics: words(&topics),
        author: Author::parse(&author).ok_or(StorageError::Value(author))?,
        replaces,
    };
    Ok(Some((note, revision)))
}

pub(super) fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_owned).collect()
}

/// A live note in the same scope saying exactly this.
pub(super) fn duplicate(
    tx: &Tx<'_>,
    workspace: &str,
    owner: Option<&str>,
    content: &str,
) -> Result<Option<String>, StorageError> {
    Ok(tx
        .query_row(
            "SELECT id FROM memories WHERE workspace_id = ?1 AND normal = ?2 AND agent_id IS ?3
             AND status IN ('current', 'proposed') LIMIT 1",
            params![workspace, normal(content), owner],
            |row| row.get(0),
        )
        .optional()?)
}

pub(super) fn corrected(
    tx: &Tx<'_>,
    note: &Note,
    id: &str,
) -> Result<Vec<(String, Note, u32)>, StorageError> {
    let Some(needed) = trust::correctable(&note.content, &graph::plain(&note.content)) else {
        return Ok(Vec::new());
    };
    let Some(terms) = Some(needed)
        .filter(|needed| !needed.is_empty())
        .or_else(|| terms(&note.content))
    else {
        return Ok(Vec::new());
    };
    let near = tx
        .prepare_cached(&format!(
            "SELECT m.id FROM memory_text
             CROSS JOIN memory_revisions r ON r.seq = memory_text.rowid
             CROSS JOIN memories m ON m.id = r.memory_id AND m.revision = r.revision
             WHERE memory_text MATCH ?1 AND m.workspace_id = ?2 AND m.agent_id IS ?3
                 AND m.id != ?4 AND m.kind != 'experience'
                 AND m.status IN ('current', 'proposed')
             ORDER BY {LEXICAL_SCORE} DESC, m.id LIMIT 32"
        ))?
        .query_map(params![terms, note.workspace, note.owner, id], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = Vec::new();
    for id in near {
        if let Some((old, revision)) = load(tx, &id)?
            && trust::corrects(&note.content, &old.content)
        {
            found.push((id, old, revision));
        }
    }
    Ok(found)
}

pub(super) fn retire(tx: &Tx<'_>, id: &str, note: &Note) -> Result<(), StorageError> {
    for (old, before, revision) in corrected(tx, note, id)? {
        let mut after = before.clone();
        after.status = MemoryStatus::Superseded;
        save(tx, &old, Some((&before, revision)), &after, None, None)?;
    }
    Ok(())
}

fn owner_id(
    connection: &Connection,
    workspace: &str,
    owner: Option<&AgentName>,
) -> Result<Option<String>, StorageError> {
    let Some(name) = owner else {
        return Ok(None);
    };
    connection
        .query_row(
            "SELECT id FROM agents WHERE workspace_id = ?1 AND name = ?2",
            [workspace, name.as_str()],
            |row| row.get(0),
        )
        .optional()?
        .map(Some)
        .ok_or_else(|| {
            StorageError::rejected(ErrorKind::UnknownAgent, format!("no agent named @{name}"))
        })
}

// A note of this workspace that has not been forgotten.
fn mine(
    connection: &Connection,
    workspace: WorkspaceId,
    id: MemoryId,
) -> Result<(Note, u32), StorageError> {
    load(connection, &id.to_string())?
        .filter(|(note, _)| {
            note.workspace == workspace.to_string() && note.status != MemoryStatus::Forgotten
        })
        .ok_or_else(|| invalid("no such note"))
}

fn expect(revision: u32, expected: u32) -> Result<(), StorageError> {
    if revision == expected {
        return Ok(());
    }
    Err(StorageError::rejected(
        ErrorKind::Conflict,
        "this note changed meanwhile; look at it again",
    ))
}

impl Database {
    /// A note the user wrote.
    pub fn remember(
        &mut self,
        workspace: WorkspaceId,
        draft: &MemoryDraft,
        request: RequestId,
    ) -> Result<MemoryView, StorageError> {
        self.remember_observed(workspace, draft, request, None)
    }

    pub(crate) fn remember_observed(
        &mut self,
        workspace: WorkspaceId,
        draft: &MemoryDraft,
        request: RequestId,
        observation: Option<&Observation>,
    ) -> Result<MemoryView, StorageError> {
        let (content, topics) = checked(&draft.content, &draft.topics)?;
        let workspace_id = workspace.to_string();
        let id = self.write(|tx| {
            let repeated: Option<String> = tx
                .query_row(
                    "SELECT id FROM memories WHERE request_id = ?1",
                    [request.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = repeated {
                return Ok(id);
            }
            let owner = owner_id(tx, &workspace_id, draft.owner.as_ref())?;
            if duplicate(tx, &workspace_id, owner.as_deref(), &content)?.is_some() {
                return Err(StorageError::rejected(
                    ErrorKind::Conflict,
                    "that is already remembered",
                ));
            }
            let id = MemoryId::new(tx.new_id()).to_string();
            let note = Note {
                workspace: workspace_id.clone(),
                owner,
                kind: draft.kind,
                urgency: draft.urgency,
                status: MemoryStatus::Current,
                content,
                topics,
                author: Author::User,
                replaces: None,
            };
            save_observed(tx, &id, None, &note, None, Some(request), observation)?;
            evidence(tx, &id, 1, None, "you wrote this", None)?;
            retire(tx, &id, &note)?;
            Ok(id)
        })?;
        self.memory_view(&id)
    }

    /// The user's correction, refused if the note moved since they read it.
    pub fn revise(
        &mut self,
        workspace: WorkspaceId,
        memory: MemoryId,
        expected: u32,
        edit: &MemoryEdit,
    ) -> Result<MemoryView, StorageError> {
        self.revise_observed(workspace, memory, expected, edit, None)
    }

    pub(crate) fn revise_observed(
        &mut self,
        workspace: WorkspaceId,
        memory: MemoryId,
        expected: u32,
        edit: &MemoryEdit,
        observation: Option<&Observation>,
    ) -> Result<MemoryView, StorageError> {
        let id = memory.to_string();
        self.write(|tx| {
            let (before, revision) = mine(tx, workspace, memory)?;
            expect(revision, expected)?;
            let mut after = before.clone();
            let (content, topics) = checked(
                edit.content.as_ref().unwrap_or(&before.content),
                edit.topics.as_ref().unwrap_or(&before.topics),
            )?;
            (after.content, after.topics) = (content, topics);
            after.urgency = edit.urgency.unwrap_or(before.urgency);
            if let Some(owner) = &edit.owner {
                after.owner = owner_id(tx, &after.workspace, owner.as_ref())?;
            }
            if after == before && observation.is_none() {
                return Ok(());
            }
            // Only new words make it the user's statement; retagging leaves whose it was.
            let reworded = after.content != before.content;
            if reworded {
                after.author = Author::User;
            }
            let retained = if !reworded && observation.is_none() {
                tx.query_row(
                    "SELECT o.locator, o.digest, o.observed_at FROM knowledge_observations o
                     JOIN memory_revisions r ON r.seq = o.seq WHERE r.memory_id = ?1 AND r.revision = ?2",
                    params![id, revision],
                    |row| Ok(Observation { locator: row.get(0)?, digest: row.get(1)?, at: protocol::Timestamp(row.get(2)?) }),
                ).optional()?
            } else {
                None
            };
            let (next, _) = save_observed(tx, &id, Some((&before, revision)), &after, None, None, observation.or(retained.as_ref()))?;
            by_user(tx, &id, next)?;
            if reworded {
                evidence(tx, &id, next, None, "you corrected this", None)?;
            }
            Ok(())
        })?;
        self.memory_view(&id)
    }

    /// Accepts or rejects a proposal. Accepting a change revises the note it was about.
    pub fn review(
        &mut self,
        workspace: WorkspaceId,
        memory: MemoryId,
        accept: bool,
    ) -> Result<(), StorageError> {
        let id = memory.to_string();
        self.write(|tx| {
            let (proposal, revision) = mine(tx, workspace, memory)?;
            if proposal.status != MemoryStatus::Proposed {
                return Err(invalid("that note is not waiting for review"));
            }
            let target = match (&proposal.replaces, accept) {
                (Some(target), true) => load(tx, target)?
                    .filter(|(note, _)| note.status == MemoryStatus::Current)
                    .map(|found| (target.clone(), found)),
                _ => None,
            };
            if !accept {
                trust::dismiss(tx, &proposal.workspace, &proposal.content)?;
            }
            let mut closed = proposal.clone();
            if accept && let Some(content) = super::learned_relations::approved(tx, &id, &proposal, revision)? {
                closed.content = content;
                closed.author = Author::User;
                closed.status = MemoryStatus::Current;
                let (next, _) = save(tx, &id, Some((&proposal, revision)), &closed, None, None)?;
                by_user(tx, &id, next)?;
                tx.execute(
                    "INSERT INTO evidence SELECT memory_id, ?2, run_id, source, quote, observed_at FROM evidence
                     WHERE memory_id = ?1 AND revision = ?3",
                    params![id, next, revision],
                )?;
                return Ok(());
            }
            closed.status = if accept && target.is_none() {
                MemoryStatus::Current
            } else {
                MemoryStatus::Superseded
            };
            let (next, _) = save(tx, &id, Some((&proposal, revision)), &closed, None, None)?;
            by_user(tx, &id, next)?;
            if closed.status == MemoryStatus::Current {
                retire(tx, &id, &closed)?;
            }
            let Some((target, (before, at))) = target else {
                return Ok(());
            };
            let mut after = before.clone();
            after.content.clone_from(&proposal.content);
            after.author = Author::User;
            let (next, _) = save(tx, &target, Some((&before, at)), &after, None, None)?;
            tx.execute(
                "INSERT INTO evidence SELECT ?1, ?2, run_id, source, quote, observed_at
                 FROM evidence WHERE memory_id = ?3",
                params![target, next, id],
            )?;
            tx.execute(
                "INSERT INTO note_sources SELECT ?1, arguments, quote FROM note_sources
                 WHERE memory_id = ?2",
                params![target, id],
            )?;
            tx.execute(
                "UPDATE memories SET outside = 1
                 WHERE id = ?1 AND (SELECT outside FROM memories WHERE id = ?2)",
                params![target, id],
            )?;
            retire(tx, &target, &after)?;
            Ok(())
        })
    }

    /// Erases a note and what was derived from it; returns how many derived notes went too.
    pub fn forget(
        &mut self,
        workspace: WorkspaceId,
        memory: MemoryId,
        expected: u32,
    ) -> Result<u32, StorageError> {
        self.scrub(|tx| {
            let (_, revision) = mine(tx, workspace, memory)?;
            expect(revision, expected)?;
            let mut queue = vec![memory.to_string()];
            let mut withheld = HashSet::new();
            let mut affected = Vec::new();
            let mut forgotten = 0_u32;
            while let Some(id) = queue.pop() {
                let Some((note, _)) = load(tx, &id)? else {
                    continue;
                };
                if note.status == MemoryStatus::Forgotten {
                    continue;
                }
                let runs = carriers(tx, &id)?;
                trust::dismiss(tx, &note.workspace, &note.content)?;
                affected.extend(vanish(tx, &id)?);
                forgotten += 1;
                for run in runs {
                    if !withheld.insert(run.clone()) {
                        continue;
                    }
                    tx.execute("UPDATE runs SET withheld = 1 WHERE id = ?1", [&run])?;
                    let derived =
                        "SELECT m.id FROM evidence e JOIN memories m ON m.id = e.memory_id
                         WHERE e.run_id = ?1 AND m.status != 'forgotten'
                         AND (m.kind = 'experience' OR m.status = 'proposed'
                           OR EXISTS(SELECT 1 FROM learned_connections p WHERE p.memory_id = m.id))";
                    queue.extend(ids(tx, derived, &run)?);
                }
                let proposals =
                    "SELECT id FROM memories WHERE replaces = ?1 AND status = 'proposed'";
                queue.extend(ids(tx, proposals, &id)?);
            }
            for run in affected {
                enforce_in(tx, run)?;
            }
            Ok(forgotten.saturating_sub(1))
        })
    }
}

pub(super) fn vanish(tx: &Tx<'_>, id: &str) -> Result<Vec<RunId>, StorageError> {
    let Some((note, revision)) = load(tx, id)? else {
        return Ok(Vec::new());
    };
    let mut gone = note.clone();
    gone.status = MemoryStatus::Forgotten;
    gone.content.clear();
    gone.topics.clear();
    let (next, hit) = save(tx, id, Some((&note, revision)), &gone, None, None)?;
    by_user(tx, id, next)?;
    erase(tx, id)?;
    Ok(hit)
}

fn by_user(tx: &Tx<'_>, id: &str, revision: u32) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE memory_revisions SET author = 'user' WHERE memory_id = ?1 AND revision = ?2",
        params![id, revision],
    )?;
    Ok(())
}

pub(super) fn ids(tx: &Tx<'_>, query: &str, value: &str) -> Result<Vec<String>, StorageError> {
    let mut statement = tx.prepare_cached(query)?;
    let ids = statement
        .query_map([value], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

// The runs that stated the note or were given it, and the runs that delegated to those.
fn carriers(tx: &Tx<'_>, id: &str) -> Result<Vec<String>, StorageError> {
    ids(
        tx,
        "WITH RECURSIVE held (run) AS (
             SELECT run_id FROM evidence WHERE memory_id = ?1 AND run_id IS NOT NULL
             UNION SELECT run_id FROM run_dependencies WHERE key = 'mem:' || ?1
             UNION SELECT k.run_id FROM knowledge_history k JOIN held h ON k.source_run = h.run
             UNION SELECT r.parent_run FROM runs r JOIN held h ON r.id = h.run
                   WHERE r.parent_run IS NOT NULL)
         SELECT run FROM held",
        id,
    )
}

fn erase(tx: &Tx<'_>, id: &str) -> Result<(), StorageError> {
    tx.execute("DELETE FROM learned_connections WHERE memory_id = ?1", [id])?;
    tx.execute("DELETE FROM note_sources WHERE memory_id = ?1", [id])?;
    graph::forget(tx, id)?;
    tx.execute(
        "DELETE FROM memory_text WHERE rowid IN
             (SELECT seq FROM memory_revisions WHERE memory_id = ?1)",
        [id],
    )?;
    tx.execute(
        "UPDATE memory_revisions SET content = '', topics = '' WHERE memory_id = ?1",
        [id],
    )?;
    tx.execute(
        "UPDATE evidence SET quote = NULL, source = '' WHERE memory_id = ?1",
        [id],
    )?;
    Ok(())
}
