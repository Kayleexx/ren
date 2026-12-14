use super::{bounded, key};
use crate::{
    storage::{
        Database, StorageError, Tx,
        memory::{invalid, private_scope, shared_scope},
        parse_id,
        policy::permission_of,
    },
    tool::Tool,
};
use protocol::{
    AgentName, ConnectionClaim, ConnectionEvidence, ConnectionQuery, ConnectionsView, EntitiesView,
    EntityMatch, Permission, Timestamp, WorkspaceId,
};
use rusqlite::{OptionalExtension, params};
use std::collections::{BTreeMap, BTreeSet};

const MAX_LINKS: usize = 16;
const OVERVIEW_WINDOW: usize = 64;
const MAX_MATCHES: usize = 8;
const NAMES_PER_READ: usize = 64;

#[derive(Clone, Copy)]
pub(super) struct Filter<'a> {
    pub(super) now: Timestamp,
    pub(super) topic: Option<&'a str>,
}

impl Database {
    pub fn connections(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        query: &ConnectionQuery,
    ) -> Result<ConnectionsView, StorageError> {
        if query.entity.as_deref().is_some_and(|name| !key(name))
            || query.alias.as_ref().is_some_and(|name| {
                name.is_empty() || name.chars().count() > 80 || name.chars().any(char::is_control)
            })
            || query.recorded_through.is_some_and(|seq| seq < 0)
            || query.before.is_some_and(|seq| seq < 0)
        {
            return Err(invalid("invalid connection query"));
        }
        self.write(|tx| {
            let workspace = workspace.to_string();
            let scopes = scopes(tx, &workspace, &reader(tx, &workspace, agent)?)?;
            Ok(bounded(tx, || {
                let filter = Filter {
                    now: tx.now(),
                    topic: None,
                };
                let (result, floor) = gather(tx, &scopes, query, false, filter)?;
                let mut result = finish(page(result, floor));
                disputes(tx, &scopes, query, &mut result, filter.now)?;
                Ok(result)
            })?
            .unwrap_or_else(|| ConnectionsView {
                limited: true,
                ..ConnectionsView::default()
            }))
        })
    }
}

impl Database {
    pub fn entities(
        &mut self,
        workspace: WorkspaceId,
        agent: &AgentName,
        text: &str,
    ) -> Result<EntitiesView, StorageError> {
        if text.is_empty() || text.chars().count() > 80 || text.chars().any(char::is_control) {
            return Err(invalid("invalid name search"));
        }
        let prefix = text.to_lowercase();
        self.write(|tx| {
            let workspace = workspace.to_string();
            let scopes = scopes(tx, &workspace, &reader(tx, &workspace, agent)?)?;
            Ok(
                bounded(tx, || matching(tx, &scopes, &prefix))?.unwrap_or_else(|| EntitiesView {
                    more: true,
                    ..EntitiesView::default()
                }),
            )
        })
    }
}

fn reader(tx: &Tx<'_>, workspace: &str, agent: &AgentName) -> Result<String, StorageError> {
    tx.query_row(
        "SELECT id FROM agents WHERE workspace_id = ?1 AND name = ?2 COLLATE NOCASE",
        params![workspace, agent.as_str()],
        |row| row.get(0),
    )
    .optional()?
    .ok_or_else(|| invalid("unknown graph reader"))
}

fn matching(tx: &Tx<'_>, scopes: &[String], prefix: &str) -> Result<EntitiesView, StorageError> {
    let end = format!("{prefix}\u{10ffff}");
    let now = tx.now().0;
    let mut found = BTreeMap::new();
    for scope in scopes {
        let source = if lagging(tx, scope)? {
            "knowledge_annotations"
        } else {
            "knowledge_edges"
        };
        for side in ["subject", "object"] {
            let mut statement = tx.prepare_cached(&format!(
                "SELECT e.{side}_alias, e.{side}, a.{side}_label FROM {source} e
                 CROSS JOIN knowledge_annotations a ON a.seq = e.seq AND a.position = e.position
                 CROSS JOIN memory_revisions r ON r.seq = a.seq
                 CROSS JOIN memories m ON m.id = r.memory_id
                 LEFT JOIN knowledge_observations evidence ON evidence.seq = a.seq
                 WHERE e.scope = ?1 AND e.{side}_alias >= ?2 AND e.{side}_alias < ?3
                   AND a.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END
                   AND m.status = 'current' AND m.revision = r.revision AND evidence.seq IS NULL
                   AND (a.valid_from IS NULL
                     OR (a.valid_from <= ?4 AND (a.valid_until IS NULL OR ?4 < a.valid_until)))
                 ORDER BY e.{side}_alias LIMIT {NAMES_PER_READ}"
            ))?;
            let mut from = prefix.to_owned();
            let mut seen = BTreeSet::new();
            while seen.len() <= MAX_MATCHES {
                let rows = statement
                    .query_map(params![scope, from, end, now], |row| {
                        Ok((row.get::<_, String>(0)?, row.get(1)?, row.get(2)?))
                    })?
                    .collect::<Result<Vec<(String, String, String)>, _>>()?;
                let Some((last, ..)) = rows.last() else {
                    break;
                };
                from = format!("{last}\u{1}");
                for (alias, entity, name) in rows {
                    let private = scope.starts_with("a:");
                    seen.insert((private, entity.clone()));
                    found.entry((alias, entity, private)).or_insert(name);
                }
            }
        }
    }
    let mut listed = BTreeSet::new();
    let mut matches: Vec<_> = found
        .into_iter()
        .filter(|((_, entity, private), _)| listed.insert((*private, entity.clone())))
        .map(|((_, entity, private), name)| EntityMatch {
            entity,
            name,
            private,
        })
        .collect();
    let more = matches.len() > MAX_MATCHES;
    matches.truncate(MAX_MATCHES);
    Ok(EntitiesView { matches, more })
}

pub(super) fn scopes(
    tx: &rusqlite::Connection,
    workspace: &str,
    agent: &str,
) -> Result<Vec<String>, StorageError> {
    let mut scopes = vec![private_scope(agent)];
    if permission_of(tx, agent, Tool::SharedMemory.name())? == Permission::Allow {
        scopes.push(shared_scope(workspace));
    }
    Ok(scopes)
}

pub(super) fn neighborhood(
    tx: &Tx<'_>,
    scopes: &[String],
    query: &ConnectionQuery,
    authoritative: bool,
    filter: Filter<'_>,
) -> Result<ConnectionsView, StorageError> {
    Ok(finish(gather(tx, scopes, query, authoritative, filter)?.0))
}

fn gather(
    tx: &Tx<'_>,
    scopes: &[String],
    query: &ConnectionQuery,
    authoritative: bool,
    filter: Filter<'_>,
) -> Result<(ConnectionsView, Option<i64>), StorageError> {
    let mut result = ConnectionsView::default();
    let mut floor = None;
    for scope in scopes {
        if query
            .private
            .is_some_and(|private| private != scope.starts_with("a:"))
        {
            continue;
        }
        let pending = lagging(tx, scope)?;
        result.lagging |= pending;
        let source = if authoritative && pending {
            "knowledge_annotations"
        } else {
            "knowledge_edges"
        };
        if let Some(entity) = &query.entity {
            for index in ["subject", "object"] {
                let candidates =
                    format!("SELECT seq, position FROM {source} WHERE scope = ?1 AND {index} = ?2");
                collect(tx, scope, query, entity, &candidates, &mut result, filter)?;
            }
        } else if let Some(alias) = &query.alias {
            for index in ["subject_alias", "object_alias"] {
                let candidates =
                    format!("SELECT seq, position FROM {source} WHERE scope = ?1 AND {index} = ?2");
                collect(
                    tx,
                    scope,
                    query,
                    &alias.to_lowercase(),
                    &candidates,
                    &mut result,
                    filter,
                )?;
            }
        } else if let Some(memory) = query.memory {
            let candidates = format!(
                "SELECT e.seq, e.position FROM memory_revisions r
                JOIN {source} e ON e.seq = r.seq WHERE r.memory_id = ?2 AND e.scope = ?1"
            );
            collect(
                tx,
                scope,
                query,
                &memory.to_string(),
                &candidates,
                &mut result,
                filter,
            )?;
        } else {
            let current = format!(
                "FROM {source} e
                CROSS JOIN memory_revisions r ON r.seq = e.seq
                CROSS JOIN memories m ON m.id = r.memory_id
                WHERE +e.scope = ?1 AND e.seq < coalesce(?2, 9223372036854775807)
                  AND CASE WHEN ?3 IS NULL THEN m.status = 'current' AND m.revision = r.revision
                      ELSE e.seq <= ?3 END"
            );
            let older: Option<i64> = tx
                .query_row(
                    &format!(
                        "SELECT DISTINCT e.seq {current}
                         ORDER BY e.seq DESC LIMIT 1 OFFSET {OVERVIEW_WINDOW}"
                    ),
                    params![scope, query.before, query.recorded_through],
                    |row| row.get(0),
                )
                .optional()?;
            floor = floor.max(older);
            let candidates = format!(
                "SELECT e.seq, e.position FROM {source} e WHERE +e.scope = ?1 AND e.seq > {}
                 ORDER BY e.seq DESC",
                older.unwrap_or(-1)
            );
            collect(tx, scope, query, "", &candidates, &mut result, filter)?;
        }
    }
    Ok((result, floor))
}

fn page(mut result: ConnectionsView, floor: Option<i64>) -> ConnectionsView {
    result
        .claims
        .sort_by_key(|claim| std::cmp::Reverse(claim.recorded_sequence));
    let cut = result
        .claims
        .get(MAX_LINKS)
        .map(|claim| claim.recorded_sequence)
        .max(floor);
    if let Some(cut) = cut {
        result.claims.retain(|claim| claim.recorded_sequence > cut);
        result.next = Some(cut + 1);
        result.limited = true;
    }
    result
}

fn disputes(
    tx: &Tx<'_>,
    scopes: &[String],
    query: &ConnectionQuery,
    result: &mut ConnectionsView,
    now: Timestamp,
) -> Result<(), StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM knowledge_annotations a
         JOIN memory_revisions r ON r.seq = a.seq
         JOIN memories m ON m.id = r.memory_id
         LEFT JOIN knowledge_observations evidence ON evidence.seq = a.seq
         WHERE a.scope = ?1 AND a.subject = ?2 AND a.predicate = 'primary_store' AND a.object <> ?3
           AND a.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END
           AND ((?7 IS NULL AND m.status = 'current' AND m.revision = r.revision)
             OR (?7 IS NOT NULL AND m.status IN ('current','superseded') AND r.seq <= ?7
               AND NOT EXISTS (SELECT 1 FROM memory_revisions newer WHERE newer.memory_id = m.id
                   AND newer.revision > r.revision AND newer.seq <= ?7)))
           AND CASE
             WHEN NOT ?9 THEN (?8 IS NOT NULL OR evidence.seq IS NULL)
               AND ((a.valid_from IS NULL AND ?8 IS NULL)
                 OR (a.valid_from <= coalesce(?8, ?6) AND (a.valid_until IS NULL OR coalesce(?8, ?6) < a.valid_until)))
             WHEN a.valid_from IS NULL AND ?4 IS NULL THEN 1
             WHEN a.valid_from IS NULL THEN ?4 <= ?6 AND (?5 IS NULL OR ?6 < ?5)
             WHEN ?4 IS NULL THEN a.valid_from <= ?6 AND (a.valid_until IS NULL OR ?6 < a.valid_until)
             ELSE (a.valid_until IS NULL OR ?4 < a.valid_until) AND (?5 IS NULL OR a.valid_from < ?5)
           END)",
    )?;
    for claim in &mut result.claims {
        if claim.predicate != "primary_store" {
            continue;
        }
        let Some(scope) = scopes
            .iter()
            .find(|scope| scope.starts_with("a:") == claim.private)
        else {
            continue;
        };
        claim.conflicting = statement.query_row(
            params![
                scope,
                claim.subject,
                claim.object,
                claim.valid_from.map(|at| at.0),
                claim.valid_until.map(|at| at.0),
                now.0,
                query.recorded_through,
                query.valid_at.map(|at| at.0),
                query.periods,
            ],
            |row| row.get(0),
        )?;
    }
    Ok(())
}

fn lagging(tx: &Tx<'_>, scope: &str) -> Result<bool, StorageError> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM knowledge_pending p
             JOIN memory_revisions r ON r.seq = p.seq JOIN memories m ON m.id = r.memory_id
             WHERE p.scope = ?1 AND m.status IN ('current', 'superseded')
               AND p.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END)
          OR (EXISTS (SELECT 1 FROM knowledge_rebuild) AND EXISTS (
              SELECT 1 FROM knowledge_annotations a JOIN memory_revisions r ON r.seq = a.seq
              JOIN memories m ON m.id = r.memory_id WHERE a.scope = ?1 AND m.status IN ('current','superseded')
              AND a.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END
              AND NOT EXISTS (SELECT 1 FROM knowledge_edges e WHERE e.seq = a.seq AND e.position = a.position)))",
        [scope], |row| row.get(0),
    )?)
}

pub(super) fn keywords(
    tx: &Tx<'_>,
    scope: &str,
    words: &[String],
    filter: Filter<'_>,
) -> Result<ConnectionsView, StorageError> {
    let mut result = ConnectionsView::default();
    if words.is_empty() {
        return Ok(result);
    }
    let words = serde_json::to_string(words)?;
    let source = if lagging(tx, scope)? {
        "knowledge_annotations"
    } else {
        "knowledge_edges"
    };
    let query = ConnectionQuery::default();
    for index in ["subject", "object", "subject_alias", "object_alias"] {
        let candidates = format!(
            "SELECT seq, position FROM {source}
             WHERE scope = ?1 AND {index} IN (SELECT value FROM json_each(?2))"
        );
        collect(tx, scope, &query, &words, &candidates, &mut result, filter)?;
    }
    Ok(finish(result))
}

fn finish(mut result: ConnectionsView) -> ConnectionsView {
    let conflicts: BTreeSet<_> = result
        .claims
        .iter()
        .filter(|claim| {
            claim.predicate == "primary_store"
                && result.claims.iter().any(|other| {
                    other.predicate == claim.predicate
                        && other.subject == claim.subject
                        && other.private == claim.private
                        && other.object != claim.object
                })
        })
        .map(|claim| (claim.private, claim.subject.clone()))
        .collect();
    for claim in &mut result.claims {
        claim.conflicting = claim.predicate == "primary_store"
            && conflicts.contains(&(claim.private, claim.subject.clone()));
    }
    result
        .claims
        .sort_by_key(|claim| std::cmp::Reverse(claim.recorded_sequence));
    result.limited |= result.claims.len() > MAX_LINKS;
    result.claims.truncate(MAX_LINKS);
    result
}

fn collect(
    tx: &Tx<'_>,
    scope: &str,
    query: &ConnectionQuery,
    target: &str,
    candidates: &str,
    result: &mut ConnectionsView,
    filter: Filter<'_>,
) -> Result<(), StorageError> {
    let sql = format!(
        "WITH candidates AS NOT MATERIALIZED ({candidates})
         SELECT a.seq, r.memory_id, r.revision, r.recorded_at, a.subject, a.subject_label,
                a.predicate, a.object, a.object_label, a.valid_from, a.valid_until,
                m.agent_id IS NOT NULL, evidence.locator, evidence.digest, evidence.observed_at
         FROM candidates c
         JOIN knowledge_annotations a ON a.seq = c.seq AND a.position = c.position
         JOIN memory_revisions r ON r.seq = a.seq
         JOIN memories m ON m.id = r.memory_id
         LEFT JOIN knowledge_observations evidence ON evidence.seq = a.seq
         WHERE a.scope = CASE WHEN m.agent_id IS NULL THEN 'w:' || m.workspace_id ELSE 'a:' || m.agent_id END
           AND ((?4 IS NULL AND m.status = 'current' AND m.revision = r.revision)
             OR (?4 IS NOT NULL AND m.status IN ('current','superseded') AND r.seq <= ?4
               AND NOT EXISTS (SELECT 1 FROM memory_revisions newer WHERE newer.memory_id = m.id
                   AND newer.revision > r.revision AND newer.seq <= ?4)))
           AND (?9 OR (a.valid_from IS NULL AND ?5 IS NULL)
             OR (a.valid_from <= coalesce(?5, ?6) AND (a.valid_until IS NULL OR coalesce(?5, ?6) < a.valid_until)))
           AND (?9 OR ?5 IS NOT NULL OR evidence.seq IS NULL)
           AND (?7 IS NULL OR instr(' ' || m.topics || ' ', ' ' || ?7 || ' ') > 0)
           AND c.seq < coalesce(?8, 9223372036854775807)
         ORDER BY c.seq DESC, c.position LIMIT ?3"
    );
    let mut statement = tx.prepare_cached(&sql)?;
    let mut rows = statement.query(params![
        scope,
        target,
        (MAX_LINKS + 1) as i64,
        query.recorded_through,
        query.valid_at.map(|at| at.0),
        filter.now.0,
        filter.topic,
        query.before,
        query.periods,
    ])?;
    while let Some(row) = rows.next()? {
        let locator: Option<String> = row.get(12)?;
        let evidence = if let Some(locator) = locator {
            Some(ConnectionEvidence {
                locator,
                sha256: row.get(13)?,
                observed_at: Timestamp(row.get(14)?),
            })
        } else {
            None
        };
        let claim = ConnectionClaim {
            recorded_sequence: row.get(0)?,
            memory: parse_id(row.get(1)?)?,
            revision: row.get(2)?,
            recorded_at: Timestamp(row.get(3)?),
            subject: row.get(4)?,
            subject_label: row.get(5)?,
            predicate: row.get(6)?,
            object: row.get(7)?,
            object_label: row.get(8)?,
            valid_from: row.get::<_, Option<i64>>(9)?.map(Timestamp),
            valid_until: row.get::<_, Option<i64>>(10)?.map(Timestamp),
            private: row.get(11)?,
            conflicting: false,
            evidence,
        };
        if !result.claims.contains(&claim) {
            result.claims.push(claim);
        }
    }
    Ok(())
}
