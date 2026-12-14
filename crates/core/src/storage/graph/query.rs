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
    AgentName, ConnectionClaim, ConnectionEvidence, ConnectionQuery, ConnectionsView, Permission,
    Timestamp, WorkspaceId,
};
use rusqlite::{OptionalExtension, params};
use std::collections::BTreeSet;

const MAX_LINKS: usize = 16;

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
        {
            return Err(invalid("invalid connection query"));
        }
        self.write(|tx| {
            let workspace = workspace.to_string();
            let agent: String = tx
                .query_row(
                    "SELECT id FROM agents WHERE workspace_id = ?1 AND name = ?2 COLLATE NOCASE",
                    params![workspace, agent.as_str()],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| invalid("unknown graph reader"))?;
            let scopes = scopes(tx, &workspace, &agent)?;
            Ok(bounded(tx, || {
                neighborhood(
                    tx,
                    &scopes,
                    query,
                    false,
                    Filter {
                        now: tx.now(),
                        topic: None,
                    },
                )
            })?
            .unwrap_or_else(|| ConnectionsView {
                limited: true,
                ..ConnectionsView::default()
            }))
        })
    }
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
    let mut result = ConnectionsView::default();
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
        }
    }
    Ok(finish(result))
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
           AND ((a.valid_from IS NULL AND ?5 IS NULL)
             OR (a.valid_from <= coalesce(?5, ?6) AND (a.valid_until IS NULL OR coalesce(?5, ?6) < a.valid_until)))
           AND (?5 IS NOT NULL OR evidence.seq IS NULL)
           AND (?7 IS NULL OR instr(' ' || m.topics || ' ', ' ' || ?7 || ' ') > 0)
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
