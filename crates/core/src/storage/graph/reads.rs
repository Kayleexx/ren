use super::{
    bounded, key,
    query::{Filter, keywords, neighborhood, scopes},
};
use crate::{
    storage::{
        Recall, Recalled, StorageError, Tx,
        memory::{invalid, shared_scope},
        notice, parse_id,
        policy::permission_of,
        recall,
    },
    tool::Tool,
};
use protocol::{ConnectionClaim, ConnectionQuery, MemoryId, Permission, RunId};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

const MAX_SEEDS: usize = 4;
const MAX_WORDS: usize = 12;
const MAX_EXPANSIONS: usize = 4;
const MAX_CONTEXT_CLAIMS: usize = 6;
const MAX_LINEAGE: usize = 32;
pub(crate) const GRAPH_SOURCE: &str = "a tracked knowledge connection";

#[derive(Debug, Serialize, Deserialize)]
struct Plan {
    words: Vec<String>,
    memories: Vec<MemoryId>,
    #[serde(default)]
    topic: Option<String>,
}

fn run_access(
    tx: &rusqlite::Connection,
    run: RunId,
) -> Result<(String, Vec<String>), StorageError> {
    let mut statement = tx.prepare_cached(
        "WITH RECURSIVE parents(id, depth) AS (
             SELECT ?1, 0 UNION ALL SELECT r.parent_run, p.depth + 1 FROM parents p
             JOIN runs r ON r.id = p.id WHERE r.parent_run IS NOT NULL AND p.depth < 4)
         SELECT r.input, a.workspace_id, a.id, p.depth FROM parents p JOIN runs r ON r.id = p.id
         JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id ORDER BY p.depth",
    )?;
    let actors = statement
        .query_map([run.to_string()], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let (input, workspace, agent) = actors
        .first()
        .ok_or_else(|| invalid("missing graph reader"))?;
    let mut visible = scopes(tx, workspace, agent)?;
    if actors.len() > 1 {
        let mut shared = visible.len() > 1;
        for (_, parent_workspace, parent) in &actors[1..] {
            shared &= parent_workspace == workspace
                && permission_of(tx, parent, Tool::SharedMemory.name())? == Permission::Allow;
        }
        visible.clear();
        if shared {
            visible.push(shared_scope(workspace));
        }
    }
    Ok((input.clone(), visible))
}

pub(in crate::storage) fn can_inspect(
    db: &rusqlite::Connection,
    run: RunId,
    memory: &str,
    revision: u32,
) -> Result<bool, StorageError> {
    let (_, scopes) = run_access(db, run)?;
    let mut statement = db.prepare_cached(
        "SELECT DISTINCT a.scope FROM knowledge_annotations a
         JOIN memory_revisions r ON r.seq = a.seq JOIN memories m ON m.id = r.memory_id
         WHERE r.memory_id = ?1 AND r.revision = ?2 AND m.status IN ('current','superseded')
           AND a.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END",
    )?;
    let mut rows = statement.query(params![memory, revision])?;
    while let Some(row) = rows.next()? {
        if scopes.contains(&row.get(0)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Default, Serialize)]
struct Grounding {
    claims: Vec<ConnectionClaim>,
    limited: bool,
}

fn hybrid(tx: &Tx<'_>, scopes: &[String], plan: &Plan) -> Result<Grounding, StorageError> {
    let mut picked = Vec::new();
    let filter = Filter {
        now: tx.now(),
        topic: plan.topic.as_deref(),
    };
    let mut limited = false;
    for scope in scopes {
        let scopes = std::slice::from_ref(scope);
        let indexed: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM knowledge_annotations WHERE scope = ?1)",
            [scope],
            |row| row.get(0),
        )?;
        if !indexed {
            continue;
        }
        let mut visited: BTreeSet<_> = plan.words.iter().cloned().collect();
        let mut first = Vec::new();
        let queries = plan.memories.iter().map(|id| ConnectionQuery {
            memory: Some(*id),
            ..Default::default()
        });
        for query in queries {
            let result = neighborhood(tx, scopes, &query, true, filter)?;
            limited |= result.limited;
            first.extend(result.claims);
        }
        let matching = keywords(tx, scope, &plan.words, filter)?;
        limited |= matching.limited;
        first.extend(matching.claims);
        let mut frontier = Vec::new();
        for claim in &first {
            for id in [&claim.subject, &claim.object] {
                if frontier.len() < MAX_EXPANSIONS && visited.insert(id.clone()) {
                    frontier.push(id.clone());
                }
            }
        }
        for id in frontier {
            let query = ConnectionQuery {
                entity: Some(id),
                ..Default::default()
            };
            let result = neighborhood(tx, scopes, &query, true, filter)?;
            limited |= result.limited;
            first.extend(result.claims);
        }
        for claim in first {
            if !picked.contains(&claim) {
                picked.push(claim);
            }
        }
    }
    limited |= picked.len() > MAX_CONTEXT_CLAIMS;
    picked.truncate(MAX_CONTEXT_CLAIMS);
    Ok(Grounding {
        claims: picked,
        limited,
    })
}

fn fingerprint(scopes: &[String], grounding: &Grounding) -> Result<Vec<u8>, StorageError> {
    Ok(Sha256::digest(serde_json::to_vec(&(scopes, grounding))?).to_vec())
}

fn evaluate(tx: &Tx<'_>, scopes: &[String], plan: &Plan) -> Result<Grounding, StorageError> {
    Ok(
        bounded(tx, || hybrid(tx, scopes, plan))?.unwrap_or_else(|| Grounding {
            limited: true,
            ..Grounding::default()
        }),
    )
}

fn has_annotations(tx: &Tx<'_>) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM knowledge_annotations)",
        [],
        |row| row.get(0),
    )?)
}

pub(in crate::storage) fn has_used_claims(tx: &Tx<'_>) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM knowledge_reads WHERE has_claims = 1 UNION ALL
            SELECT 1 FROM tool_operations WHERE superseded = 0 AND json_extract(reads, '$.graph.has_claims') = 1)",
        [],
        |row| row.get(0),
    )?)
}

fn plan(input: &str, recall: &Recall) -> Result<Plan, StorageError> {
    let mut words = Vec::new();
    for word in input.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-') {
        let word = word.to_ascii_lowercase();
        if word.len() >= 3 && key(&word) && recall::terms(&word).is_some() && !words.contains(&word)
        {
            words.push(word);
        }
        if words.len() == MAX_WORDS {
            break;
        }
    }
    let memories = recall
        .notes
        .iter()
        .filter(|note| !note.experience)
        .take(MAX_SEEDS)
        .map(|note| parse_id(note.id.clone()))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Plan {
        words,
        memories,
        topic: None,
    })
}

pub(in crate::storage) fn read(
    tx: &Tx<'_>,
    run: RunId,
    recall: &Recall,
) -> Result<Vec<Recalled>, StorageError> {
    if !has_annotations(tx)? {
        return Ok(Vec::new());
    }
    let run_key = run.to_string();
    let (input, scopes) = run_access(tx, run)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT query FROM knowledge_reads WHERE run_id = ?1",
            [&run_key],
            |row| row.get(0),
        )
        .optional()?;
    let plan = if let Some(query) = existing {
        serde_json::from_str(&query)?
    } else {
        plan(&input, recall)?
    };
    let grounding = evaluate(tx, &scopes, &plan)?;
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_reads VALUES (?1, ?2, ?3, ?4)",
        params![
            run_key,
            serde_json::to_string(&plan)?,
            fingerprint(&scopes, &grounding)?,
            !grounding.claims.is_empty()
        ],
    )?;
    render(tx, run, &scopes, grounding)
}

fn render(
    tx: &Tx<'_>,
    run: RunId,
    scopes: &[String],
    grounding: Grounding,
) -> Result<Vec<Recalled>, StorageError> {
    grounding
        .claims
        .into_iter()
        .map(|claim| {
            let id = claim.memory.to_string();
            notice::depend(tx, run, &format!("mem:{id}"))?;
            if let Some(scope) = scopes
                .iter()
                .find(|scope| scope.starts_with("a:") == claim.private)
            {
                for key in [&claim.subject, &claim.object] {
                    notice::depend(tx, run, &format!("graph:{scope}:{key}"))?;
                }
            }
            let time = match (claim.valid_from, claim.valid_until) {
                (Some(start), Some(end)) => format!("valid from {} to {} Unix ms", start.0, end.0),
                (Some(start), None) => format!("valid from {} Unix ms", start.0),
                _ => "validity dates unknown".to_owned(),
            };
            Ok(Recalled {
                id,
                revision: claim.revision,
                why: GRAPH_SOURCE,
                experience: false,
                text: format!(
                    "[{}] {} {} {} ({time}; source {}@{})",
                    if claim.conflicting {
                        "competing recorded claim"
                    } else {
                        "recorded claim"
                    },
                    claim.subject_label,
                    claim.predicate.replace('_', " "),
                    claim.object_label,
                    claim.memory,
                    claim.revision
                ),
            })
        })
        .collect()
}

#[derive(Debug, Serialize, Deserialize)]
pub(in crate::storage) struct SearchRead {
    plan: Plan,
    fingerprint: Vec<u8>,
    has_claims: bool,
}

pub(in crate::storage) fn read_search(
    tx: &Tx<'_>,
    run: RunId,
    query: &str,
    topic: Option<&str>,
    versions: &[String],
) -> Result<(SearchRead, Vec<Recalled>), StorageError> {
    let (_, scopes) = run_access(tx, run)?;
    let mut plan = plan(query, &Recall::default())?;
    plan.topic = topic.map(str::to_owned);
    plan.memories = versions
        .iter()
        .take(MAX_SEEDS)
        .filter_map(|version| version.split_once('@'))
        .map(|(id, _)| parse_id(id.to_owned()))
        .collect::<Result<Vec<_>, _>>()?;
    let result = evaluate(tx, &scopes, &plan)?;
    let read = SearchRead {
        plan,
        fingerprint: fingerprint(&scopes, &result)?,
        has_claims: !result.claims.is_empty(),
    };
    Ok((read, render(tx, run, &scopes, result)?))
}

pub(in crate::storage) fn search_holds(
    tx: &Tx<'_>,
    run: RunId,
    read: &SearchRead,
) -> Result<bool, StorageError> {
    let (_, scopes) = run_access(tx, run)?;
    Ok(read.fingerprint == fingerprint(&scopes, &evaluate(tx, &scopes, &read.plan)?)?)
}

fn own_holds(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let stored: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT query, fingerprint FROM knowledge_reads WHERE run_id = ?1",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((query, previous)) = stored else {
        if !has_annotations(tx)? {
            return Ok(true);
        }
        let read: bool = tx.query_row(
            "SELECT read_seq IS NOT NULL FROM runs WHERE id = ?1",
            [run.to_string()],
            |row| row.get(0),
        )?;
        if !read {
            return Ok(true);
        }
        let (input, scopes) = run_access(tx, run)?;
        let plan = plan(&input, &recall::recall_now(tx, run)?)?;
        let current = evaluate(tx, &scopes, &plan)?;
        return Ok(current.claims.is_empty() && !current.limited);
    };
    let (_, scopes) = run_access(tx, run)?;
    let grounding = evaluate(tx, &scopes, &serde_json::from_str(&query)?)?;
    Ok(previous == fingerprint(&scopes, &grounding)?)
}

const LINEAGE: &str = "WITH RECURSIVE sources(id) AS (
    SELECT ?1
    UNION SELECT h.source_run FROM sources s JOIN knowledge_history h ON h.run_id = s.id
    UNION SELECT r.id FROM sources s JOIN runs r ON r.parent_run = s.id
        JOIN tool_operations o ON o.id = r.parent_operation
        WHERE r.status = 'completed' AND o.status = 'succeeded' AND o.superseded = 0
    LIMIT ?2)
    SELECT s.id, (r.withheld OR r.outdated), (coalesce(k.has_claims, 0) OR EXISTS (SELECT 1 FROM tasks t JOIN tool_operations o ON o.task_id = t.id
        WHERE t.run_id = s.id AND o.superseded = 0 AND json_extract(o.reads, '$.graph.has_claims') = 1))
    FROM sources s JOIN runs r ON r.id = s.id LEFT JOIN knowledge_reads k ON k.run_id = s.id";

struct Source {
    run: RunId,
    withheld: bool,
    has_claims: bool,
}

fn lineage(tx: &Tx<'_>, run: RunId) -> Result<Vec<Source>, StorageError> {
    let mut statement = tx.prepare_cached(LINEAGE)?;
    let mut rows = statement.query(params![run.to_string(), MAX_LINEAGE as i64 + 1])?;
    let mut sources = Vec::new();
    while let Some(row) = rows.next()? {
        sources.push(Source {
            run: parse_id(row.get(0)?)?,
            withheld: row.get(1)?,
            has_claims: row.get(2)?,
        });
    }
    Ok(sources)
}

pub(in crate::storage) fn used(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    if !has_used_claims(tx)? {
        return Ok(false);
    }
    let sources = lineage(tx, run)?;
    Ok(sources.len() > MAX_LINEAGE || sources.iter().any(|source| source.has_claims))
}

fn reusable(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let sources = lineage(tx, run)?;
    if sources.len() > MAX_LINEAGE {
        return Ok(false);
    }
    for source in sources {
        if source.withheld
            || !own_holds(tx, source.run)?
            || !crate::storage::freshness::graph_searches_hold(tx, source.run)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(in crate::storage) fn history(
    tx: &Tx<'_>,
    run: RunId,
    previous: RunId,
) -> Result<bool, StorageError> {
    if !used(tx, previous)? {
        return Ok(true);
    }
    let count: u32 = tx.query_row(
        "SELECT count(*) FROM knowledge_history WHERE run_id = ?1 AND source_run != ?2",
        [run.to_string(), previous.to_string()],
        |row| row.get(0),
    )?;
    if count >= 8 || !reusable(tx, previous)? {
        return Ok(false);
    }
    tx.execute(
        "INSERT OR IGNORE INTO knowledge_history VALUES (?1, ?2)",
        params![run.to_string(), previous.to_string()],
    )?;
    Ok(true)
}

pub(in crate::storage) fn holds(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    if !own_holds(tx, run)? {
        return Ok(false);
    }
    let mut statement =
        tx.prepare_cached("SELECT source_run FROM knowledge_history WHERE run_id = ?1")?;
    let sources = statement
        .query_map([run.to_string()], |row| row.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    for source in sources {
        if !reusable(tx, parse_id(source)?)? {
            return Ok(false);
        }
    }
    Ok(true)
}
