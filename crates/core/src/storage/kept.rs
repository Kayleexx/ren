use super::{
    Database, OwnEdit, RunConfig, StorageError, Tx, attach::Attached, edits, needle, objective,
    parse_id,
};
use protocol::{
    AgentName, BrokenView, ErrorKind, EventKind, Holding, KeptView, RunId, WorkspaceId,
    state::RunState,
};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeMap;

pub const MAX_KEPT: u32 = 1000;
const MIN_QUOTE: usize = 8;
const MOST_QUOTES: usize = 20;
const MOST_EARLIER: u32 = 20;

#[derive(Clone, Debug)]
pub struct Read {
    pub call: String,
    pub under: Option<String>,
    pub tool: String,
    pub arguments: String,
    pub before: String,
    pub edited: Vec<OwnEdit>,
}

#[derive(Clone, Debug)]
pub struct Claim {
    pub id: String,
    pub text: String,
    pub cited: Vec<String>,
    pub quotes: Vec<String>,
    pub noted: Vec<String>,
    pub check: Option<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct Kept {
    pub run: RunId,
    pub agent: AgentName,
    pub input: String,
    pub limit: usize,
    pub reads: Vec<Read>,
    pub claims: Vec<Claim>,
}

pub(super) fn keep(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let added = tx.execute(
        "INSERT OR IGNORE INTO kept (run_id, kept_at) VALUES (?1, ?2)",
        params![run.to_string(), tx.now().0],
    )?;
    replace_redone(tx, run)?;
    if added > 0 && count(tx)? > MAX_KEPT {
        tx.execute("DELETE FROM kept WHERE run_id = ?1", [run.to_string()])?;
        return Ok(false);
    }
    Ok(true)
}

fn count(tx: &Tx<'_>) -> Result<u32, StorageError> {
    Ok(tx.query_row("SELECT count(*) FROM kept", [], |row| row.get(0))?)
}

pub(super) fn left_out(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let unkept = tx.query_row(
        "SELECT status = 'completed' AND NOT EXISTS (SELECT 1 FROM kept WHERE run_id = ?1)
         FROM runs WHERE id = ?1",
        [run.to_string()],
        |row| row.get::<_, bool>(0),
    )?;
    Ok(unkept && count(tx)? >= MAX_KEPT)
}

fn replace_redone(tx: &Tx<'_>, run: RunId) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE kept SET auto = 1 WHERE run_id = ?1 AND EXISTS (
             SELECT 1 FROM kept k JOIN runs o ON o.id = k.run_id
             JOIN sessions os ON os.id = o.session_id
             JOIN runs n ON n.id = ?1 JOIN sessions ns ON ns.id = n.session_id
             WHERE o.id != n.id AND k.auto = 1 AND os.agent_id = ns.agent_id
               AND substr(o.input, 1, instr(o.input || ?2, ?2) - 1)
                 = substr(n.input, 1, instr(n.input || ?2, ?2) - 1))",
        params![run.to_string(), super::redo::ASKED],
    )?;
    let mut statement = tx.prepare_cached(
        "WITH asked (id, agent, question) AS (
             SELECT r.id, s.agent_id,
                    substr(r.input, 1, instr(r.input || ?2, ?2) - 1)
             FROM runs r JOIN sessions s ON s.id = r.session_id
             WHERE r.id = ?1 OR r.id IN (SELECT run_id FROM kept
                 WHERE json_extract(verdict_json, '$.holding') = 'broken'))
         DELETE FROM kept WHERE run_id IN (
             SELECT old.id FROM asked old JOIN asked new
             ON new.id = ?1 AND old.id != ?1
                 AND old.agent = new.agent AND old.question = new.question)
         RETURNING run_id",
    )?;
    let dropped = statement
        .query_map(params![run.to_string(), super::redo::ASKED], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for old in dropped {
        tx.event(EventKind::KeptChanged {
            run: parse_id(old)?,
        })?;
    }
    Ok(())
}

pub(super) fn reads(tx: &Tx<'_>, run: RunId) -> Result<Vec<Read>, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id, under) AS (SELECT ?1, NULL
             UNION ALL SELECT r.id, coalesce(t.under, o.call_id) FROM runs r
             JOIN tree t ON r.parent_run = t.id
             JOIN tool_operations o ON o.id = r.parent_operation)
         SELECT o.call_id, tree.under, o.tool, o.arguments_json, o.outcome_json, o.rowid
         FROM tree
         JOIN tasks k ON k.run_id = tree.id JOIN tool_operations o ON o.task_id = k.id
         WHERE o.status = 'succeeded' AND o.superseded = 0
           AND o.tool IN ('list_files', 'read_file', 'search_files', 'web_fetch')
         ORDER BY o.rowid",
    )?;
    let rows = statement
        .query_map([run.to_string()], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let own = edits::own(tx, run)?;
    let mut reads = attachments(tx, run)?;
    let called = rows
        .into_iter()
        .map(|(call, under, tool, arguments, outcome, at)| {
            Ok(Read {
                call: call.unwrap_or_default(),
                under,
                tool,
                arguments,
                before: serde_json::from_str(&outcome)?,
                edited: edits::later(&own, at),
            })
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    reads.extend(called);
    Ok(reads)
}

fn attachments(tx: &Tx<'_>, run: RunId) -> Result<Vec<Read>, StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE tree (id, under) AS (SELECT ?1, NULL
             UNION ALL SELECT r.id, coalesce(t.under, o.call_id) FROM runs r
             JOIN tree t ON r.parent_run = t.id
             JOIN tool_operations o ON o.id = r.parent_operation)
         SELECT tree.under, r.attached FROM tree JOIN runs r ON r.id = tree.id
         WHERE r.attached IS NOT NULL ORDER BY r.rowid",
    )?;
    let rows = statement
        .query_map([run.to_string()], |row| {
            Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut found = Vec::new();
    for (under, attached) in rows {
        let attached: Vec<Attached> = serde_json::from_str(&attached)?;
        for file in attached {
            if let Some((tool, arguments)) = file.observed() {
                found.push(Read {
                    call: format!("@{}", file.label()),
                    under: under.clone(),
                    tool,
                    arguments,
                    before: file.content,
                    edited: Vec::new(),
                });
            }
        }
    }
    Ok(found)
}

fn earlier_reads(tx: &Tx<'_>, run: RunId, answer: &str) -> Result<Vec<Read>, StorageError> {
    let wanted = quoted(answer);
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let mut statement = tx.prepare_cached(
        "SELECT o.id FROM runs r JOIN runs o ON o.session_id = r.session_id
         WHERE r.id = ?1 AND o.rowid < r.rowid AND o.parent_run IS NULL AND o.withheld = 0
         ORDER BY o.rowid DESC LIMIT ?2",
    )?;
    let earlier = statement
        .query_map(params![run.to_string(), MOST_EARLIER], |row| {
            row.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for id in earlier {
        let mut found = reads(tx, parse_id(id)?)?;
        found.retain(|read| shows(read, &wanted));
        if !found.is_empty() {
            return Ok(found);
        }
    }
    Ok(Vec::new())
}

fn shows(read: &Read, quotes: &[String]) -> bool {
    let shown = needle(&read.before);
    quotes.iter().any(|quote| shown.contains(&needle(quote)))
}

fn pairs(value: &serde_json::Value, found: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(fields) => {
            for (name, value) in fields {
                let plain = match value {
                    serde_json::Value::Object(_) | serde_json::Value::Array(_) => {
                        pairs(value, found);
                        continue;
                    }
                    serde_json::Value::String(text) => text.clone(),
                    other => other.to_string(),
                };
                for name in [format!("\"{name}\""), name.clone()] {
                    for sign in [':', '='] {
                        for mark in ["", "\"", "'"] {
                            found.push(format!("{name}{sign}{mark}{plain}{mark}"));
                        }
                    }
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|item| pairs(item, found)),
        _ => {}
    }
}

fn quoted(answer: &str) -> Vec<String> {
    let body = answer.trim();
    let body = body
        .strip_prefix("```json")
        .and_then(|rest| rest.strip_suffix("```"))
        .unwrap_or(body);
    if let Ok(value) = serde_json::from_str(body) {
        let mut found = Vec::new();
        pairs(&value, &mut found);
        return found;
    }
    let mut found: Vec<&str> = Vec::new();
    let mut fenced = false;
    for line in answer.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
        } else if fenced {
            found.push(line.trim());
        } else {
            for marks in [&['`'][..], &['"', '\u{201c}', '\u{201d}']] {
                found.extend(line.split(marks).skip(1).step_by(2));
            }
        }
    }
    found
        .into_iter()
        .filter(|part| {
            part.contains("\":") || part.contains(|c: char| c.is_whitespace() || c == '=')
        })
        .filter(|part| needle(part).chars().count() >= MIN_QUOTE)
        .map(str::to_owned)
        .collect()
}

fn whole_answer(input: &str, answer: Option<&str>, reads: &[Read]) -> Claim {
    let mut quotes = quoted(answer.unwrap_or_default());
    if !quotes.is_empty() {
        let shown: Vec<String> = reads.iter().map(|read| needle(&read.before)).collect();
        quotes.retain(|quote| {
            let quote = needle(quote);
            shown.iter().any(|text| text.contains(&quote))
        });
        quotes.truncate(MOST_QUOTES);
    }
    Claim {
        id: "answer".to_owned(),
        text: input.to_owned(),
        cited: reads.iter().map(|read| read.call.clone()).collect(),
        quotes,
        noted: Vec::new(),
        check: None,
    }
}

fn claims(tx: &Tx<'_>, run: RunId) -> Result<Vec<Claim>, StorageError> {
    if !objective::coordinator(tx, run)? {
        return Ok(Vec::new());
    }
    let mut quotes: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut checks: BTreeMap<String, (String, String)> = BTreeMap::new();
    let mut noted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut statement = tx.prepare_cached(
        "SELECT o.arguments_json FROM tool_operations o JOIN tasks t ON t.id = o.task_id
         WHERE t.run_id = ?1 AND o.tool = 'progress' AND o.status = 'succeeded'
           AND o.superseded = 0 ORDER BY o.rowid",
    )?;
    for arguments in statement.query_map([run.to_string()], |row| row.get::<_, String>(0))? {
        let Ok(arguments) = serde_json::from_str(&arguments?) else {
            continue;
        };
        for update in objective::stated(&arguments) {
            if !update.evidence.is_empty() {
                quotes.insert(update.id.clone(), update.evidence);
            }
            if !update.noted.is_empty() {
                noted.insert(update.id.clone(), update.noted);
            }
            if let Some(check) = update.check {
                checks.insert(update.id, check);
            }
        }
    }
    Ok(objective::requirements(tx, run)?
        .into_iter()
        .filter(|r| r.state == protocol::RequirementState::Done && !r.removed)
        .map(|r| Claim {
            quotes: quotes
                .remove(&r.id)
                .unwrap_or_default()
                .into_iter()
                .filter(|quote| !r.evidence.contains(quote))
                .collect(),
            noted: noted.remove(&r.id).unwrap_or_default(),
            check: r.check.as_ref().and_then(|_| checks.remove(&r.id)),
            cited: r.evidence,
            id: r.id,
            text: r.text,
        })
        .collect())
}

impl Database {
    pub fn set_kept(&mut self, run: RunId, on: bool) -> Result<(), StorageError> {
        let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason);
        if on && self.run(run)?.status != RunState::Completed {
            return Err(refuse("only a finished result can be kept"));
        }
        self.write(|tx| {
            if !on {
                tx.execute("DELETE FROM kept WHERE run_id = ?1", [run.to_string()])?;
            } else if !keep(tx, run)? {
                return Err(refuse("too many results are kept; stop keeping one first"));
            }
            tx.event(EventKind::KeptChanged { run })?;
            Ok(())
        })
    }

    pub fn kept(
        &mut self,
        workspace: WorkspaceId,
        run: Option<RunId>,
    ) -> Result<Vec<Kept>, StorageError> {
        let wanted = run.map(|run| run.to_string());
        self.write(|tx| {
            let mut statement = tx.prepare_cached(
                "SELECT r.id, a.name, substr(r.input, 1, 200), r.config_json,
                        r.result FROM kept k
                 JOIN runs r ON r.id = k.run_id JOIN sessions s ON s.id = r.session_id
                 JOIN agents a ON a.id = s.agent_id
                 WHERE a.workspace_id = ?1 AND (?2 IS NULL OR r.id = ?2) AND r.withheld = 0
                     AND NOT EXISTS (SELECT 1 FROM draft_runs x JOIN drafts d ON d.id = x.draft_id
                         WHERE x.run_id = r.id AND d.state IN ('open', 'discarded'))
                 ORDER BY k.kept_at, r.rowid",
            )?;
            let found = statement
                .query_map(params![workspace.to_string(), wanted], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            found
                .into_iter()
                .map(|(id, agent, input, config, answer)| {
                    let run: RunId = parse_id(id)?;
                    let mut reads = reads(tx, run)?;
                    let mut claims = claims(tx, run)?;
                    if claims.is_empty()
                        && objective::coordinator(tx, run)?
                        && !objective::requirements(tx, run)?.is_empty()
                    {
                        claims.push(Claim {
                            cited: Vec::new(),
                            ..whole_answer(&input, None, &[])
                        });
                    }
                    if claims.is_empty() {
                        let answer_text = answer.as_deref().unwrap_or_default();
                        let quotes = quoted(answer_text);
                        if !reads.iter().any(|read| shows(read, &quotes)) {
                            reads.extend(earlier_reads(tx, run, answer_text)?);
                        }
                        claims.push(whole_answer(&input, answer.as_deref(), &reads));
                    }
                    let config: RunConfig = serde_json::from_str(&config)?;
                    Ok(Kept {
                        limit: crate::harness::output_limit(&config),
                        run,
                        agent: AgentName::try_from(agent.clone())
                            .map_err(|_| StorageError::Value(agent))?,
                        input,
                        reads,
                        claims,
                    })
                })
                .collect()
        })
    }

    pub fn kept_runs(&self) -> Result<Vec<(WorkspaceId, RunId)>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT a.workspace_id, r.id FROM kept k JOIN runs r ON r.id = k.run_id
             JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
             WHERE r.withheld = 0 AND NOT EXISTS (SELECT 1 FROM draft_runs x
                 JOIN drafts d ON d.id = x.draft_id
                 WHERE x.run_id = r.id AND d.state IN ('open', 'discarded'))",
        )?;
        let found = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        found
            .into_iter()
            .map(|(workspace, run)| Ok((parse_id(workspace)?, parse_id(run)?)))
            .collect()
    }

    pub(super) fn broken(&self, workspace: WorkspaceId) -> Result<Vec<BrokenView>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT k.verdict_json FROM kept k JOIN runs r ON r.id = k.run_id
             JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
             WHERE a.workspace_id = ?1 AND r.withheld = 0
               AND json_extract(k.verdict_json, '$.holding') = 'broken'
             ORDER BY k.kept_at, r.rowid LIMIT 50",
        )?;
        let found = statement
            .query_map([workspace.to_string()], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        found
            .into_iter()
            .map(|verdict| {
                let view: KeptView = serde_json::from_str(&verdict)?;
                let broken = view.items.iter().filter(|i| i.holding == Holding::Broken);
                Ok(BrokenView {
                    broken: u32::try_from(broken.count()).unwrap_or(u32::MAX),
                    total: u32::try_from(view.items.len()).unwrap_or(u32::MAX),
                    run: view.run,
                    agent: view.agent,
                    input: view.input,
                })
            })
            .collect()
    }

    pub fn verdict(&self, run: RunId) -> Result<Option<KeptView>, StorageError> {
        let found: Option<(Option<String>, bool, Option<String>)> = self
            .connection
            .query_row(
                "SELECT verdict_json, auto, blocked FROM kept WHERE run_id = ?1",
                [run.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((Some(verdict), auto, blocked)) = found else {
            return Ok(None);
        };
        Ok(Some(KeptView {
            auto,
            blocked,
            ..serde_json::from_str(&verdict)?
        }))
    }

    pub fn record_check(&mut self, view: &KeptView) -> Result<(), StorageError> {
        let verdict = serde_json::to_string(view)?;
        self.write(|tx| {
            let before: Option<String> = tx
                .query_row(
                    "SELECT verdict_json FROM kept WHERE run_id = ?1",
                    [view.run.to_string()],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            let before: Option<KeptView> = before.map(|v| serde_json::from_str(&v)).transpose()?;
            let same = before.as_ref().map_or(view.holding == Holding::Holds, |b| {
                b.items == view.items && b.unwatched == view.unwatched
            });
            if !same {
                tx.event(EventKind::KeptChanged { run: view.run })?;
            }
            tx.execute(
                "UPDATE kept SET checked_at = ?2, verdict_json = ?3 WHERE run_id = ?1",
                params![view.run.to_string(), view.checked_at.0, verdict],
            )?;
            Ok(())
        })
    }
}
