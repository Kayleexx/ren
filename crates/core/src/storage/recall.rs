//! What an agent is given and what it may note down. An agent reads its own notes, the project's
//! rules, and other shared notes only when the user allowed it.
//!
//! Each read records its dependencies in the same transaction as the data, including searches
//! that found nothing.

use super::{
    Database, Execution, StorageError, Tx,
    execution::owned,
    finish::answer_call,
    freshness::{Reads, log_position},
    history,
    memory::{
        Note, checked, corrected, duplicate, evidence, load, private_scope, retire, save,
        shared_scope,
    },
    notice, parse_id,
    policy::{grant_key, permission_of},
    sources, trust,
};
use crate::tool::Tool;
use protocol::{
    Author, MemoryId, MemoryKind, MemoryStatus, OperationId, Permission, RunId, Urgency,
};
use rusqlite::params;

const MAX_NOTES: usize = 6;
const MAX_EXPERIENCES: usize = 2;
const MAX_DECISIONS: usize = 8;
const MAX_SEARCHED: usize = 10;
const MAX_TERMS: usize = 12;
pub(super) const MAX_KEPT_EXPERIENCES: usize = 200;
const MAX_ARCHIVED_AT_ONCE: usize = 32;

pub(super) const LEXICAL_SCORE: &str =
    "(length(CAST(highlight(memory_text, 0, char(1), char(2)) AS BLOB))
    - length(CAST(memory_text.content AS BLOB))) * 1.0 / (64 + length(CAST(memory_text.content AS BLOB)))";

/// Words too common to say what a text is about.
const COMMON: &str = "the and for are was were with that this from have has had you your our what \
    which how why when where who does did can could would should will about into than then them \
    they there here its not but all any some please tell give make use using used want need";

/// A full-text query matching any of the telling words.
pub(super) fn terms(text: &str) -> Option<String> {
    let mut found: Vec<String> = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        let word = word.to_lowercase();
        let telling = word.chars().count() >= 3 && !COMMON.split_whitespace().any(|c| c == word);
        // A prefix match lets "database" find "databases".
        let word = format!("\"{word}\"*");
        if telling && !found.contains(&word) {
            found.push(word);
        }
        if found.len() == MAX_TERMS {
            break;
        }
    }
    (!found.is_empty()).then(|| found.join(" OR "))
}

/// One note as a model sees it.
#[derive(Clone, Debug)]
pub struct Recalled {
    pub id: String,
    pub revision: u32,
    pub text: String,
    pub why: &'static str,
    pub experience: bool,
}

impl Recalled {
    pub(super) fn version(&self) -> String {
        format!("{}@{}", self.id, self.revision)
    }
}

/// Rules go with the instructions; everything else is background the model may weigh.
#[derive(Clone, Debug, Default)]
pub struct Recall {
    pub rules: Vec<Recalled>,
    pub notes: Vec<Recalled>,
}

struct Reader {
    agent: String,
    workspace: String,
    shared: bool,
    delegated: bool,
}

struct Found {
    recalled: Recalled,
    shared: bool,
    by_user: bool,
}

fn vouched(tx: &Tx<'_>, reader: &Reader, found: Vec<Found>) -> Result<Vec<Found>, StorageError> {
    let refusing = history::any_denied(tx)?;
    let mut kept = Vec::with_capacity(found.len());
    'notes: for mut entry in found {
        if !entry.by_user {
            let mut statement = tx.prepare_cached(
                "SELECT DISTINCT run_id FROM evidence WHERE memory_id = ?1 AND run_id IS NOT NULL",
            )?;
            let sources = statement
                .query_map([&entry.recalled.id], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for source in sources {
                let source: RunId = parse_id(source)?;
                if refusing && history::barred(tx, &reader.agent, source)? {
                    continue 'notes;
                }
                if entry.recalled.experience && history::outdated(tx, source)? {
                    entry.recalled.text =
                        entry
                            .recalled
                            .text
                            .replacen("[earlier]", "[earlier, outdated]", 1);
                }
            }
        }
        kept.push(entry);
    }
    Ok(kept)
}

fn reader(tx: &Tx<'_>, run: RunId) -> Result<Reader, StorageError> {
    let (agent, workspace, delegated): (String, String, bool) = tx.query_row(
        "SELECT a.id, a.workspace_id, r.parent_run IS NOT NULL FROM runs r JOIN sessions s ON s.id = r.session_id
         JOIN agents a ON a.id = s.agent_id WHERE r.id = ?1",
        [run.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let shared = permission_of(tx, &agent, Tool::SharedMemory.name())? == Permission::Allow;
    Ok(Reader {
        agent,
        workspace,
        shared,
        delegated,
    })
}

// `?1` workspace, `?2` agent, `?3` whether shared notes may be read.
const VISIBLE: &str = "m.workspace_id = ?1 AND m.status = 'current' AND NOT m.stale
    AND (m.agent_id = ?2 OR (m.agent_id IS NULL AND (?3 OR m.urgency = 'rule')))
    AND (NOT ?6 OR NOT EXISTS (SELECT 1 FROM memory_revisions mr
        JOIN knowledge_annotations ka ON ka.seq = mr.seq
        WHERE mr.memory_id = m.id AND mr.revision = m.revision))";

/// The parts of a note query; all fixed text from this module, never input. `?4` is `value`.
struct Query<'a> {
    from: &'a str,
    condition: &'a str,
    order: &'a str,
}

fn query(
    tx: &Tx<'_>,
    reader: &Reader,
    parts: &Query<'_>,
    value: &str,
    limit: usize,
) -> Result<Vec<Found>, StorageError> {
    let Query {
        from,
        condition,
        order,
    } = parts;
    let sql = format!(
        "SELECT m.id, m.revision, m.content, m.kind, m.urgency, m.author,
                m.agent_id IS NULL, EXISTS (
                    SELECT 1 FROM memory_revisions mr JOIN knowledge_annotations ka ON ka.seq = mr.seq
                    WHERE mr.memory_id = m.id AND mr.revision = m.revision)
         FROM {from} WHERE {condition} AND {VISIBLE} ORDER BY {order} LIMIT ?5"
    );
    let mut statement = tx.prepare_cached(&sql)?;
    let limit = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = statement.query_map(
        params![
            reader.workspace,
            reader.agent,
            reader.shared,
            value,
            limit,
            reader.delegated
        ],
        |row| {
            let (mut content, kind, urgency, author): (String, String, String, String) =
                (row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?);
            if row.get::<_, bool>(7)? {
                content = super::graph::plain(&content);
            }
            let experience = kind == "experience";
            let mut label = match (urgency.as_str(), kind.as_str()) {
                ("decision", _) => "decision",
                (_, "experience") => "earlier",
                (_, kind) => kind,
            }
            .to_owned();
            if kind != "experience" {
                label.push_str(match author.as_str() {
                    "user" => ", from the user",
                    _ => ", noted by an agent",
                });
            }
            Ok(Found {
                recalled: Recalled {
                    id: row.get(0)?,
                    revision: row.get(1)?,
                    text: format!("[{label}] {}", content.replace('\n', " ")),
                    why: "",
                    experience,
                },
                shared: row.get(6)?,
                by_user: author == "user",
            })
        },
    )?;
    let found = rows.collect::<Result<Vec<_>, _>>()?;
    drop(statement);
    vouched(tx, reader, found)
}

fn search(
    tx: &Tx<'_>,
    reader: &Reader,
    terms: &str,
    condition: &str,
    limit: usize,
) -> Result<Vec<Found>, StorageError> {
    let parts = Query {
        // `CROSS JOIN` keeps the matches outermost, so cost follows them and not every note.
        from: "memory_text CROSS JOIN memory_revisions r ON r.seq = memory_text.rowid
               CROSS JOIN memories m ON m.id = r.memory_id AND m.revision = r.revision",
        condition: &format!("memory_text MATCH ?4 AND ({condition})"),
        order: &format!("{LEXICAL_SCORE} DESC, m.updated_at DESC, m.id DESC"),
    };
    query(tx, reader, &parts, terms, limit)
}

fn depend_on(
    tx: &Tx<'_>,
    run: RunId,
    reader: &Reader,
    found: &[Found],
) -> Result<(), StorageError> {
    for entry in found {
        notice::depend(tx, run, &format!("mem:{}", entry.recalled.id))?;
    }
    // Taking access away must end runs that already received shared notes.
    if reader.shared && found.iter().any(|entry| entry.shared) {
        let key = grant_key(&reader.agent, Tool::SharedMemory.name());
        notice::depend(tx, run, &key)?;
    }
    Ok(())
}

pub(super) fn rules_for(tx: &Tx<'_>, run: RunId) -> Result<Vec<(String, String)>, StorageError> {
    let parts = Query {
        from: "memories m",
        condition: "m.urgency = 'rule'",
        order: "m.updated_at, m.id",
    };
    let found = query(tx, &reader(tx, run)?, &parts, "", usize::MAX)?;
    Ok(found
        .into_iter()
        .map(|found| (found.recalled.id.to_string(), found.recalled.text))
        .collect())
}

fn current_notes(
    tx: &Tx<'_>,
    reader: &Reader,
    run: RunId,
    session: &str,
    with_notes: bool,
) -> Result<(Vec<Found>, Vec<Found>), StorageError> {
    let input: String = tx.query_row(
        "SELECT input FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let listed = |condition, order, limit| {
        let parts = Query {
            from: "memories m",
            condition,
            order,
        };
        query(tx, reader, &parts, "", limit)
    };
    let mut rules = listed("m.urgency = 'rule'", "m.updated_at, m.id", usize::MAX)?;
    because(&mut rules, "a rule in force");
    if !with_notes {
        return Ok((rules, Vec::new()));
    }
    let mut notes = listed(
        "m.urgency = 'decision'",
        "m.updated_at DESC, m.id DESC",
        MAX_DECISIONS,
    )?;
    because(&mut notes, "a current project decision");
    if let Some(terms) = terms(&input) {
        let mut relevant = search(
            tx,
            reader,
            &terms,
            "m.urgency != 'rule' AND m.kind != 'experience'",
            MAX_NOTES,
        )?;
        because(&mut relevant, "shares words with the request");
        for found in relevant {
            if !notes.iter().any(|n| n.recalled.id == found.recalled.id) {
                notes.push(found);
            }
        }
        // This conversation is already in the history; experiences are from others.
        let elsewhere = format!(
            "m.kind = 'experience' AND NOT EXISTS (SELECT 1 FROM evidence e
                 JOIN runs x ON x.id = e.run_id
                 WHERE e.memory_id = m.id AND x.session_id = '{session}')"
        );
        let mut similar = search(tx, reader, &terms, &elsewhere, MAX_EXPERIENCES)?;
        because(&mut similar, "an earlier task with similar words");
        notes.extend(similar);
    }
    Ok((rules, notes))
}

pub(super) fn recall(
    tx: &Tx<'_>,
    execution: &Execution,
    with_notes: bool,
) -> Result<Recall, StorageError> {
    let run = execution.run;
    let reader = reader(tx, run)?;
    for scope in [
        private_scope(&reader.agent),
        shared_scope(&reader.workspace),
    ] {
        notice::depend(tx, run, &format!("rules:{scope}"))?;
    }
    notice::depend(tx, run, &format!("scope:{}", private_scope(&reader.agent)))?;
    if reader.shared {
        let scope = shared_scope(&reader.workspace);
        notice::depend(tx, run, &format!("scope:{scope}"))?;
    }
    let session = execution.session.to_string();
    let (rules, notes) = current_notes(tx, &reader, run, &session, with_notes)?;
    depend_on(tx, run, &reader, &rules)?;
    depend_on(tx, run, &reader, &notes)?;
    let plain = |found: Vec<Found>| found.into_iter().map(|f| f.recalled).collect();
    Ok(Recall {
        rules: plain(rules),
        notes: plain(notes),
    })
}

pub(super) fn recall_now(tx: &Tx<'_>, run: RunId) -> Result<Recall, StorageError> {
    let reader = reader(tx, run)?;
    let session: String = tx.query_row(
        "SELECT session_id FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get(0),
    )?;
    let (rules, notes) = current_notes(tx, &reader, run, &session, true)?;
    let plain = |found: Vec<Found>| found.into_iter().map(|f| f.recalled).collect();
    Ok(Recall {
        rules: plain(rules),
        notes: plain(notes),
    })
}

fn searched(
    tx: &Tx<'_>,
    reader: &Reader,
    query: &str,
    topic: Option<&str>,
) -> Result<Vec<Found>, StorageError> {
    let condition = match topic {
        Some(topic) => format!("instr(' ' || m.topics || ' ', ' {topic} ') > 0"),
        None => "1".to_owned(),
    };
    match terms(query) {
        Some(terms) => search(tx, reader, &terms, &condition, MAX_SEARCHED),
        None => Ok(Vec::new()),
    }
}

pub(super) fn search_now(
    tx: &Tx<'_>,
    run: RunId,
    query: &str,
    topic: Option<&str>,
) -> Result<Vec<String>, StorageError> {
    let reader = reader(tx, run)?;
    let topic = topic.and_then(protocol::topic);
    let found = searched(tx, &reader, query, topic.as_deref())?;
    Ok(found.iter().map(|f| f.recalled.version()).collect())
}

fn because(found: &mut [Found], why: &'static str) {
    for entry in found {
        entry.recalled.why = why;
    }
}

pub(super) fn held(
    tx: &Tx<'_>,
    run: RunId,
    id: &str,
    why: &'static str,
) -> Result<Option<Recalled>, StorageError> {
    let reader = reader(tx, run)?;
    let parts = Query {
        from: "memories m",
        condition: "m.id = ?4",
        order: "m.id",
    };
    let mut found = query(tx, &reader, &parts, id, 1)?;
    because(&mut found, why);
    depend_on(tx, run, &reader, &found)?;
    Ok(found.pop().map(|entry| entry.recalled))
}

impl Database {
    /// The `recall_memory` tool: an explicit search, optionally within one topic.
    pub fn recall_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        query: &str,
        topic: Option<&str>,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let run = execution.run;
            let reader = reader(tx, run)?;
            let topic = topic.and_then(protocol::topic);
            let mut scopes = vec![private_scope(&reader.agent)];
            if reader.shared {
                scopes.push(shared_scope(&reader.workspace));
            }
            for scope in scopes {
                match &topic {
                    // A note whose topic is unknown could belong to this one.
                    Some(topic) => {
                        notice::depend(tx, run, &format!("topic:{scope}:{topic}"))?;
                        notice::depend(tx, run, &format!("unclassified:{scope}"))?;
                    }
                    None => notice::depend(tx, run, &format!("scope:{scope}"))?,
                }
            }
            let found = searched(tx, &reader, query, topic.as_deref())?;
            depend_on(tx, run, &reader, &found)?;
            let versions: Vec<String> = found.iter().map(|f| f.recalled.version()).collect();
            let (graph, related) =
                super::graph::read_search(tx, run, query, topic.as_deref(), &versions)?;
            tx.execute(
                "UPDATE tool_operations SET reads = ?2 WHERE id = ?1",
                params![
                    operation.to_string(),
                    serde_json::to_string(&Reads {
                        seq: log_position(tx)?,
                        query: query.to_owned(),
                        topic: topic.clone(),
                        found: versions,
                        graph: Some(graph),
                    })?
                ],
            )?;
            let output = if found.is_empty() && related.is_empty() {
                "nothing remembered matches".to_owned()
            } else {
                let lines: Vec<&str> = found
                    .iter()
                    .map(|f| f.recalled.text.as_str())
                    .chain(related.iter().map(|claim| claim.text.as_str()))
                    .collect();
                lines.join("\n")
            };
            answer_call(
                tx,
                run,
                &execution.session.to_string(),
                &operation.to_string(),
                call,
                true,
                &output,
            )
        })
    }

    /// The `remember` tool. A model can only add a private note of ordinary urgency.
    pub fn remember_tool(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call: &str,
        kind: MemoryKind,
        content: &str,
        topics: &[String],
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let run = execution.run.to_string();
            let reader = reader(tx, execution.run)?;
            let (succeeded, output) = match checked(&crate::tool::hidden(content), topics) {
                Err(error) => (false, format!("error: {error}")),
                Ok((content, topics)) => {
                    let owner = Some(reader.agent.as_str());
                    match duplicate(tx, &reader.workspace, owner, &content)? {
                        Some(id) => {
                            let revision: u32 = tx.query_row(
                                "SELECT revision FROM memories WHERE id = ?1",
                                [&id],
                                |row| row.get(0),
                            )?;
                            evidence(tx, &id, revision, Some(&run), "", None)?;
                            (true, "already remembered".to_owned())
                        }
                        None => {
                            let said = trust::said(tx, &execution.session.to_string())?;
                            if trust::dismissed(tx, &reader.workspace, &content, &said)? {
                                return answer_call(
                                    tx,
                                    execution.run,
                                    &execution.session.to_string(),
                                    &operation.to_string(),
                                    call,
                                    true,
                                    "the user removed this note; not saved",
                                );
                            }
                            let id = MemoryId::new(tx.new_id()).to_string();
                            let mut note = Note {
                                workspace: reader.workspace.clone(),
                                owner: Some(reader.agent.clone()),
                                kind,
                                urgency: Urgency::Knowledge,
                                status: MemoryStatus::Current,
                                content,
                                topics,
                                author: Author::Agent,
                                replaces: None,
                            };
                            let old = corrected(tx, &note, &id)?;
                            let live = |n: &Note| n.status == MemoryStatus::Current;
                            let review = super::graph::used(tx, execution.run)?
                                || !trust::supported(&note.content, &said)
                                || old.iter().any(|(_, n, _)| n.author == Author::User);
                            if review {
                                note.status = MemoryStatus::Proposed;
                                note.replaces =
                                    old.into_iter().find(|(_, n, _)| live(n)).map(|o| o.0);
                            }
                            let model = execution.config.model.identity();
                            save(tx, &id, None, &note, Some(&model), None)?;
                            evidence(tx, &id, 1, Some(&run), "", None)?;
                            if !trust::supported(&note.content, &said) {
                                super::origin::carry(tx, &id, &[execution.run])?;
                            }
                            if !review {
                                retire(tx, &id, &note)?;
                            }
                            if review {
                                sources::link(tx, &id, &[&run], &note.content)?;
                            }
                            (
                                true,
                                if review {
                                    "proposed for review, not saved yet: it is not in the user's own words; \
                                     tell them it waits for their yes in /memory"
                                } else {
                                    "remembered"
                                }
                                .to_owned(),
                            )
                        }
                    }
                }
            };
            answer_call(
                tx,
                execution.run,
                &execution.session.to_string(),
                &operation.to_string(),
                call,
                succeeded,
                &output,
            )
        })
    }
}

fn clip(text: &str, chars: usize) -> String {
    let mut clipped: String = text.chars().take(chars).collect();
    if clipped.len() < text.len() {
        clipped.push('…');
    }
    clipped
}

fn archive_old_experiences(tx: &Tx<'_>, newest: &Note) -> Result<(), StorageError> {
    let old = tx
        .prepare_cached(
            "SELECT id FROM memories WHERE workspace_id = ?1 AND agent_id = ?2
             AND status = 'current' AND kind = 'experience'
             ORDER BY updated_at DESC, id DESC LIMIT ?3 OFFSET ?4",
        )?
        .query_map(
            params![
                newest.workspace,
                newest.owner,
                MAX_ARCHIVED_AT_ONCE as i64,
                MAX_KEPT_EXPERIENCES as i64
            ],
            |row| row.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    for id in old {
        if let Some((note, revision)) = load(tx, &id)? {
            let mut archived = note.clone();
            archived.status = MemoryStatus::Superseded;
            save(tx, &id, Some((&note, revision)), &archived, None, None)?;
        }
    }
    Ok(())
}

pub(super) fn take_back(tx: &Tx<'_>, run: &str) -> Result<(), StorageError> {
    let told = super::memory::ids(
        tx,
        "SELECT m.id FROM evidence e JOIN memories m ON m.id = e.memory_id
         WHERE e.run_id = ?1 AND m.kind = 'experience' AND m.status = 'current'",
        run,
    )?;
    for id in told {
        if let Some((note, revision)) = load(tx, &id)? {
            let mut undone = note.clone();
            undone.status = MemoryStatus::Superseded;
            save(tx, &id, Some((&note, revision)), &undone, None, None)?;
        }
    }
    Ok(())
}

/// Records what was asked and answered, as part of accepting the answer. No model is involved.
pub(super) fn experience(tx: &Tx<'_>, run: RunId, answer: &str) -> Result<(), StorageError> {
    let (input, skipped): (String, bool) = tx.query_row(
        "SELECT input, parent_run IS NOT NULL OR withheld FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if skipped || super::graph::used(tx, run)? {
        return Ok(());
    }
    let reader = reader(tx, run)?;
    let id = MemoryId::new(tx.new_id()).to_string();
    let note = Note {
        workspace: reader.workspace,
        owner: Some(reader.agent),
        kind: MemoryKind::Experience,
        urgency: Urgency::Knowledge,
        status: MemoryStatus::Current,
        content: format!(
            "Asked: {}\nAnswered: {}",
            clip(&crate::tool::hidden(&input), 200),
            clip(&crate::tool::hidden(answer), 400)
        ),
        topics: Vec::new(),
        author: Author::Agent,
        replaces: None,
    };
    save(tx, &id, None, &note, None, None)?;
    evidence(tx, &id, 1, Some(&run.to_string()), "", None)?;
    super::origin::carry(tx, &id, &[run])?;
    archive_old_experiences(tx, &note)
}
