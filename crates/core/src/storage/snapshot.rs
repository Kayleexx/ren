use super::{
    Attached, Database, Entry, Execution, Recall, Recalled, StorageError, Tx,
    attach::attached,
    budget,
    delegate::park,
    execution::{owned, record_response},
    freshness::{self, Boundary, Redo, Seen, Verdict},
    graph, history, objective,
    policy::enforce_in,
    recall::{held, recall},
    transcript::{folded, transcript},
};
use crate::{
    context::Fold,
    model::{ModelResponse, Role},
};
use protocol::{ErrorKind, InvocationId, RunId, state::WaitReason};
use rusqlite::{OptionalExtension, params};

const MAX_CHANGES: usize = 8;
pub(super) const MAX_EARLIER: usize = 20;
const UNANSWERED_CHARS: usize = 2_000;
const UNANSWERED_EACH: usize = 600;
const CLOSING: &str = "The budget for this request is almost used up, so tools are off: answer now \
    with what you have, and say what is left undone.";

#[derive(Debug)]
pub enum Begin<T> {
    Ready(InvocationId, T),
    Ended,
    Repaired,
    Stopped(&'static str),
}

#[derive(Debug, Default)]
pub struct Snapshot {
    pub history: Vec<Entry>,
    pub recall: Recall,
    pub changes: Vec<(i64, Recalled)>,
    pub earlier: Vec<Earlier>,
    pub files: Vec<Attached>,
    pub connections: Vec<Recalled>,
    pub cited: Vec<String>,
    pub objective: Option<String>,
    pub paused: Option<String>,
    pub folded: Vec<String>,
    pub checks: Vec<(i64, String)>,
}

#[derive(Debug)]
pub struct Earlier {
    pub run: RunId,
    pub asked: String,
    pub answered: String,
}

#[derive(Clone, Debug)]
pub struct Block {
    pub kind: &'static str,
    pub source: String,
    pub revision: u32,
    pub tokens: usize,
    pub why: &'static str,
    pub after_seq: Option<i64>,
}

fn carried(
    tx: &Tx<'_>,
    execution: &Execution,
) -> Result<Vec<(String, String, Option<i64>)>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT b.kind, b.source, b.after_seq FROM context_blocks b
         WHERE b.invocation_id = (
             SELECT m.invocation_id FROM session_messages m
             WHERE m.session_id = ?3 AND +m.run_id = ?1 AND m.superseded = 0
               AND m.invocation_id IS NOT NULL
             ORDER BY m.seq DESC LIMIT 1)
           AND b.kind IN ('note', 'change') AND b.why != ?2
         ORDER BY b.position",
    )?;
    let run = execution.run;
    let blocks = statement
        .query_map(
            [
                run.to_string(),
                graph::GRAPH_SOURCE.to_owned(),
                execution.session.to_string(),
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?
        .collect::<Result<_, _>>()?;
    Ok(blocks)
}

fn earlier(tx: &Tx<'_>, execution: &Execution) -> Result<Vec<Earlier>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT id, input, CASE WHEN EXISTS (SELECT 1 FROM edits e WHERE e.run_id = runs.id
                 AND e.state = 'undone') THEN
             '[undone: the user undid the file changes made here]' || char(10)
             WHEN outdated THEN
             '[outdated: information behind this report has changed]' || char(10) ELSE '' END
             || coalesce(result, '') FROM runs
         WHERE session_id = ?1 AND status = 'completed' AND withheld = 0 AND id != ?2
             AND (hurried = 0 OR rowid < (SELECT rowid FROM runs WHERE id = ?2))
         ORDER BY rowid DESC LIMIT ?3",
    )?;
    let rows = statement
        .query_map(
            params![
                execution.session.to_string(),
                execution.run.to_string(),
                MAX_EARLIER as i64
            ],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(run, asked, answered)| {
            Ok(Earlier {
                run: super::parse_id(run)?,
                asked,
                answered,
            })
        })
        .collect()
}

fn joined(first: Option<String>, second: Option<String>) -> Option<String> {
    match (first, second) {
        (Some(first), Some(second)) => Some(format!("{first}\n\n{second}")),
        (first, second) => first.or(second),
    }
}

fn unanswered(tx: &Tx<'_>, execution: &Execution) -> Result<Option<String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT r.input, (SELECT group_concat('@' || a.name || ' (' || c.status || ')', ', ')
                 FROM runs c JOIN sessions s ON s.id = c.session_id
                 JOIN agents a ON a.id = s.agent_id
                 WHERE c.parent_run = r.id AND c.withheld = 0)
         FROM runs r WHERE r.session_id = ?1 AND r.parent_run IS NULL AND r.withheld = 0
             AND r.status IN ('cancelled', 'failed')
             AND r.rowid < (SELECT rowid FROM runs WHERE id = ?2)
         ORDER BY r.rowid DESC LIMIT ?3",
    )?;
    let inputs = statement
        .query_map(
            params![
                execution.session.to_string(),
                execution.run.to_string(),
                MAX_EARLIER as i64
            ],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut left = UNANSWERED_CHARS;
    let mut said: Vec<String> = inputs
        .iter()
        .map(|(input, helped)| {
            let helped = helped
                .as_ref()
                .map(|who| format!(" [that turn had asked {who}]"));
            ends(input, UNANSWERED_EACH) + &helped.unwrap_or_default()
        })
        .map_while(|input| {
            left = left.checked_sub(input.chars().count())?;
            Some(format!("- {input}"))
        })
        .collect();
    if said.is_empty() {
        return Ok(None);
    }
    said.reverse();
    Ok(Some(format!(
        "Earlier in this conversation the user sent the messages below and got no answer, \
         because each turn was cancelled or failed. They are not tasks. Do not do what they \
         ask, not even in part, unless the request at the end asks for it again. Rules in \
         them, such as what never to touch, still hold: if the request would break one, leave \
         that thing alone and say so.\n<not-answered>\n{}\n</not-answered>",
        said.join("\n")
    )))
}

fn ends(text: &str, chars: usize) -> String {
    let all = text.chars().count();
    if all <= chars {
        return text.to_owned();
    }
    let head: String = text.chars().take(chars / 2).collect();
    let tail: String = text.chars().skip(all - chars / 2).collect();
    format!("{head} … {tail}")
}

fn paused(tx: &Tx<'_>, execution: &Execution) -> Result<Option<String>, StorageError> {
    let found: Option<(String, String, bool)> = tx
        .query_row(
            "SELECT r.input, t.id, EXISTS (SELECT 1 FROM drafts d
                 JOIN draft_files f ON f.draft_id = d.id
                 WHERE d.session_id = r.session_id AND d.state = 'open')
             FROM sessions s INDEXED BY sessions_by_agent
             CROSS JOIN runs r INDEXED BY runs_by_session
                 ON r.session_id = s.id AND r.status IN ('running', 'waiting')
             CROSS JOIN tasks t ON t.run_id = r.id
             WHERE s.agent_id = (SELECT agent_id FROM sessions WHERE id = ?1) AND s.delegated = 0
                 AND r.hurried = 0 AND (SELECT hurried FROM runs WHERE id = ?2)
             ORDER BY r.status = 'running' DESC, r.rowid LIMIT 1",
            [execution.session.to_string(), execution.run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((input, task, drafted)) = found else {
        return Ok(None);
    };
    let mut statement = tx.prepare_cached(
        "SELECT tool, substr(arguments_json, 1, 60) FROM tool_operations
         WHERE task_id = ?1 AND superseded = 0 ORDER BY rowid DESC LIMIT 5",
    )?;
    let steps = statement
        .query_map([task], |row| {
            Ok(format!(
                "{} {}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let asked: String = input.chars().take(200).collect();
    let done = if steps.is_empty() {
        "no steps yet".to_owned()
    } else {
        format!("latest steps: {}", steps.join("; "))
    };
    let where_it_is = if drafted {
        " This chat's file changes are waiting for review and are not in the user's files yet."
    } else {
        ""
    };
    Ok(Some(format!(
        "Work of yours is paused while you answer: {asked}\n{done}. Do not continue it now.{where_it_is}"
    )))
}

fn unfinished(tx: &Tx<'_>, execution: &Execution) -> Result<Option<String>, StorageError> {
    let (session, run) = (execution.session.to_string(), execution.run.to_string());
    let agent: String = tx
        .query_row(
            "SELECT agent_id FROM sessions s WHERE id = ?1 AND delegated = 0 AND NOT EXISTS
         (SELECT 1 FROM runs r WHERE r.session_id = s.id AND r.id != ?2)",
            [&session, &run],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default();
    if agent.is_empty() {
        return Ok(None);
    }
    let found = tx
        .prepare_cached(
            "SELECT r.id, r.input, r.status FROM sessions s
             INDEXED BY sessions_by_agent
             CROSS JOIN runs r INDEXED BY runs_by_session ON r.session_id = s.id
             WHERE s.agent_id = ?1 AND s.delegated = 0 AND r.status IN ('failed', 'cancelled')
                 AND r.withheld = 0 AND r.rowid < (SELECT rowid FROM runs WHERE id = ?2)
                 AND NOT EXISTS (SELECT 1 FROM runs c WHERE c.continues = r.id)
             ORDER BY r.rowid DESC LIMIT 3",
        )?
        .query_map([&agent, &run], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let refusing = history::any_denied(tx)?;
    let mut lines = String::new();
    for (id, input, status) in found {
        if refusing && history::barred(tx, &agent, super::parse_id(id)?)? {
            continue;
        }
        let input = crate::tool::hidden(&input.replace('\n', " "));
        lines.push_str(&format!("\n- {input:.150} ({status})"));
    }
    Ok((!lines.is_empty()).then(|| {
        format!("Unfinished from earlier conversations, not to be resumed unless asked:{lines}")
    }))
}

fn gather(
    tx: &Tx<'_>,
    execution: &Execution,
    history_bytes: usize,
) -> Result<Option<Gathered>, StorageError> {
    let run = execution.run;
    let (read, turns, last): (bool, bool, i64) = tx.query_row(
        "SELECT r.read_seq IS NOT NULL,
             EXISTS (SELECT 1 FROM session_messages m
                 WHERE m.run_id = r.id AND m.role = 'assistant' AND m.superseded = 0),
             coalesce((SELECT m.seq FROM session_messages m
                 WHERE m.session_id = ?2 AND +m.run_id = r.id AND m.superseded = 0
                 ORDER BY m.seq DESC LIMIT 1), 0)
         FROM runs r WHERE r.id = ?1",
        [run.to_string(), execution.session.to_string()],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut continuing = read && turns;
    let mut added = Vec::new();
    if continuing {
        match freshness::assess(tx, run)? {
            Verdict::Fresh => {}
            Verdict::Noted(notes) | Verdict::Added(notes) => added = notes,
            Verdict::Redo(redo) => {
                if !freshness::rewind(tx, run, &redo, None)? {
                    return Ok(None);
                }
                if matches!(redo.boundary, Boundary::Operations(_)) {
                    return Ok(Some(Gathered::Repaired));
                }
                continuing = false;
            }
        }
    }
    let mut before = if continuing {
        carried(tx, execution)?
    } else {
        Vec::new()
    };
    let appended = before.iter().filter(|(kind, ..)| kind == "change").count();
    if appended + added.len() > MAX_CHANGES {
        let redo = Redo {
            reason: "too much changed to append",
            boundary: Boundary::Start,
            changed: Vec::new(),
        };
        if !freshness::rewind(tx, run, &redo, None)? {
            return Ok(None);
        }
        continuing = false;
        added.clear();
        before.clear();
    }
    let mut recall = recall(tx, execution, !continuing)?;
    let mut changes = Vec::new();
    if continuing {
        recall.notes.clear();
        for (kind, id, after) in before {
            let why = if kind == "note" {
                "kept from the first call"
            } else {
                "added while the task ran"
            };
            if let Some(note) = held(tx, run, &id, why)? {
                match after {
                    Some(after) => changes.push((after, note)),
                    None => recall.notes.push(note),
                }
            }
        }
        for id in added {
            if let Some(note) = held(tx, run, &id, "added while the task ran")? {
                changes.push((last, note));
            }
        }
    }
    let connections = graph::read(tx, run, &recall)?;
    let closing = budget::closing(tx, run)?;
    if closing {
        let root = budget::root_of(tx, run)?;
        tx.execute(
            "UPDATE runs SET cut = 1 WHERE id IN (?1, ?2)",
            [run.to_string(), root.to_string()],
        )?;
    }
    let mut transcript = transcript(tx, execution, history_bytes)?;
    let mut earlier = earlier(tx, execution)?;
    if graph::has_used_claims(tx)? {
        let mut seen = std::collections::HashSet::new();
        let sources = earlier
            .iter()
            .map(|entry| entry.run)
            .chain(transcript.iter().rev().map(|entry| entry.run))
            .filter(|source| *source != run && seen.insert(*source));
        let mut skipped = std::collections::HashSet::new();
        for source in sources {
            if !graph::history(tx, run, source)? {
                skipped.insert(source);
            }
        }
        transcript.retain(|entry| !skipped.contains(&entry.run));
        earlier.retain(|entry| !skipped.contains(&entry.run));
    }
    let older: std::collections::HashSet<RunId> = transcript
        .iter()
        .map(|entry| entry.run)
        .chain(earlier.iter().map(|entry| entry.run))
        .filter(|source| *source != run)
        .collect();
    let refusing = history::any_denied(tx)?;
    let mut barred = std::collections::HashSet::new();
    let mut outdated = std::collections::HashSet::new();
    let agent: String = tx.query_row(
        "SELECT agent_id FROM sessions WHERE id = ?1",
        [execution.session.to_string()],
        |row| row.get(0),
    )?;
    for source in older {
        if refusing && history::barred(tx, &agent, source)? {
            barred.insert(source);
        } else if history::outdated(tx, source)? {
            outdated.insert(source);
        }
    }
    transcript.retain_mut(|entry| {
        if barred.contains(&entry.run) {
            return false;
        }
        if !outdated.contains(&entry.run) {
            return true;
        }
        entry.message.tool_calls.clear();
        entry.message.role != Role::Tool && !entry.message.content.is_empty()
    });
    earlier.retain(|entry| !barred.contains(&entry.run));
    Ok(Some(Gathered::Ready(Box::new(Snapshot {
        history: transcript,
        recall,
        changes,
        earlier,
        files: attached(tx, run)?,
        connections,
        cited: Vec::new(),
        objective: None,
        paused: joined(
            match paused(tx, execution)? {
                Some(paused) => Some(paused),
                None => unfinished(tx, execution)?,
            },
            joined(
                unanswered(tx, execution)?,
                closing.then(|| CLOSING.to_owned()),
            ),
        ),
        folded: folded(tx, run)?,
        checks: super::check::feedback(tx, run)?,
    }))))
}

enum Gathered {
    Ready(Box<Snapshot>),
    Repaired,
}

fn seen(snapshot: &Snapshot) -> Seen {
    let all = snapshot
        .recall
        .rules
        .iter()
        .chain(&snapshot.recall.notes)
        .chain(snapshot.changes.iter().map(|(_, note)| note));
    let mut seen = Seen::default();
    for note in all {
        if note.experience {
            seen.earlier.push(note.version());
        } else {
            seen.ranked.push(note.version());
        }
    }
    seen
}

impl Database {
    pub(crate) fn begin_aside(
        &mut self,
        execution: &Execution,
        record: &str,
        blocks: &[Block],
    ) -> Result<Option<InvocationId>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let input: usize = blocks.iter().map(|block| block.tokens).sum();
            let reserve = input as u64 + u64::from(execution.config.model.token_limits().1);
            let over = enforce_in(tx, execution.run)?
                || budget::stopped(tx, execution.run)?.is_some()
                || budget::check(tx, execution.run, reserve)?.is_some();
            (!over)
                .then(|| open(tx, execution, record, reserve, blocks))
                .transpose()
        })
    }

    pub(crate) fn end_aside(
        &mut self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            record_response(tx, invocation, response)
        })
    }

    pub fn begin_invocation<T>(
        &mut self,
        execution: &Execution,
        history_bytes: usize,
        prepare: impl FnOnce(Snapshot) -> Result<(T, String, Vec<Block>, Vec<Fold>), String>,
    ) -> Result<Begin<T>, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            if enforce_in(tx, execution.run)? {
                return Ok(Begin::Ended);
            }
            if budget::stopped(tx, execution.run)?.is_some() {
                park(tx, execution, WaitReason::Input)?;
                return Ok(Begin::Ended);
            }
            let session = execution.session.to_string();
            freshness::age_reports(tx, &session)?;
            let coordinating = objective::coordinator(tx, execution.run)?;
            if objective::asynchronous(tx, execution.run)? {
                objective::deliver(tx, execution)?;
            }
            let mut snapshot = match gather(tx, execution, history_bytes)? {
                None => {
                    if budget::stopped(tx, execution.run)?.is_some() {
                        park(tx, execution, WaitReason::Input)?;
                    }
                    return Ok(Begin::Ended);
                }
                Some(Gathered::Repaired) => return Ok(Begin::Repaired),
                Some(Gathered::Ready(snapshot)) => *snapshot,
            };
            if coordinating {
                (snapshot.objective, snapshot.cited) = objective::status(tx, execution.run)?;
            }
            let mut used = seen(&snapshot);
            used.reports = freshness::current_reports(tx, &session)?;
            let recalled = serde_json::to_string(&used)?;
            let (request, record, mut blocks, folds) = prepare(snapshot)
                .map_err(|reason| StorageError::rejected(ErrorKind::InvalidInput, reason))?;
            let input: usize = blocks.iter().map(|block| block.tokens).sum();
            let reserve = input as u64 + u64::from(execution.config.model.token_limits().1);
            if let Some(limit) = budget::check(tx, execution.run, reserve)? {
                return match budget::scope(tx, execution.run)? {
                    budget::Scope::Objective(root) => {
                        budget::stop(tx, root, limit.stop())?;
                        park(tx, execution, WaitReason::Input)?;
                        Ok(Begin::Ended)
                    }
                    budget::Scope::Tree(_) => Ok(Begin::Stopped(limit.reason())),
                };
            }
            if coordinating {
                let revision = objective::revision(tx, execution.run)?;
                for block in blocks.iter_mut().filter(|block| block.kind == "objective") {
                    block.revision = revision;
                }
            }
            let id = open(tx, execution, &record, reserve, &blocks)?;
            let run = execution.run.to_string();
            let mut fold = tx.prepare_cached(
                "UPDATE session_messages SET folded = ?3, shown = ?4
                 WHERE session_id = ?1 AND seq = ?2",
            )?;
            let mut called = tx.prepare_cached(
                "UPDATE tool_operations SET folded = 1 WHERE superseded = 0 AND invocation_id =
                     (SELECT invocation_id FROM session_messages WHERE session_id = ?1 AND seq < ?2
                          AND run_id = (SELECT run_id FROM session_messages
                              WHERE session_id = ?1 AND seq = ?2)
                          AND role = 'assistant' ORDER BY seq DESC LIMIT 1)
                   AND call_id =
                     (SELECT tool_call_id FROM session_messages WHERE session_id = ?1 AND seq = ?2)",
            )?;
            for Fold { seq, gone, shown } in folds {
                fold.execute(params![session, seq, if gone { 2 } else { 1 }, shown])?;
                called.execute(params![session, seq])?;
            }
            drop((fold, called));
            tx.execute(
                "UPDATE runs SET read_seq = ?2, recalled = ?3 WHERE id = ?1",
                params![run, freshness::log_position(tx)?, recalled],
            )?;
            Ok(Begin::Ready(id, request))
        })
    }
}

fn open(
    tx: &Tx<'_>,
    execution: &Execution,
    record: &str,
    reserve: u64,
    blocks: &[Block],
) -> Result<InvocationId, StorageError> {
    let id = InvocationId::new(tx.new_id());
    let generation: Option<u32> = tx
        .query_row(
            "SELECT generation FROM runs WHERE id = ?1",
            [execution.run.to_string()],
            |row| row.get(0),
        )
        .optional()?;
    tx.execute(
        "INSERT INTO model_invocations (id, attempt_id, status, request_json,
             created_at, generation, reserved) VALUES (?1, ?2, 'intent', ?3, ?4, ?5, ?6)",
        params![
            id.to_string(),
            execution.attempt.to_string(),
            record,
            tx.now().0,
            generation.unwrap_or(0),
            reserve as i64
        ],
    )?;
    let mut insert =
        tx.prepare_cached("INSERT INTO context_blocks VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
    for (position, block) in blocks.iter().enumerate() {
        insert.execute(params![
            id.to_string(),
            position as i64,
            block.kind,
            block.source,
            block.revision,
            block.tokens as i64,
            block.why,
            block.after_seq
        ])?;
    }
    Ok(id)
}
