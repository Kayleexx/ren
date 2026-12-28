use super::{Database, StorageError};
use crate::{
    guard::{self, Outgoing},
    web,
};
use protocol::{RunId, SessionId};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct Browsed {
    pub(crate) given: HashSet<String>,
    allowed: HashSet<String>,
    sites: HashSet<String>,
    refused: HashSet<String>,
    pub(crate) searches: usize,
    pub(crate) pages: usize,
}

impl Browsed {
    pub(crate) fn allows(&self, address: &str) -> bool {
        web::same(address).is_some_and(|same| {
            self.given.contains(&same)
                || self.allowed.contains(&same)
                || web::site(&same).is_some_and(|site| self.sites.contains(&site))
        })
    }

    pub(crate) fn refuses(&self, address: &str) -> bool {
        web::same(address).is_some_and(|same| self.refused.contains(&same))
    }
}

pub(super) const SITE: &str = "site:";
const CORPUS: usize = 4 << 20;

const ROOT: &str = "WITH RECURSIVE up (id, parent) AS (
        SELECT id, parent_run FROM runs WHERE id = ?1
        UNION ALL SELECT r.id, r.parent_run FROM runs r JOIN up ON r.id = up.parent),
    tree (id) AS (SELECT id FROM up WHERE parent IS NULL
        UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)";

impl Database {
    pub fn web_search_service(&self) -> Result<Option<String>, StorageError> {
        Ok(self
            .connection
            .query_row("SELECT service FROM web_search", [], |row| row.get(0))
            .optional()?)
    }

    pub fn set_web_search_service(&mut self, service: Option<&str>) -> Result<(), StorageError> {
        self.write(|tx| {
            tx.execute("DELETE FROM web_search", [])?;
            if let Some(service) = service {
                tx.execute("INSERT INTO web_search VALUES (1, ?1)", params![service])?;
            }
            Ok(())
        })
    }

    pub(crate) fn asked_links(&self, run: RunId) -> Result<Vec<String>, StorageError> {
        asked_links(&self.connection, run)
    }

    pub(crate) fn linked(&self, session: SessionId) -> Result<bool, StorageError> {
        let mut asked = self.connection.prepare_cached(
            "SELECT input FROM runs WHERE session_id = ?1 AND parent_run IS NULL",
        )?;
        let mut rows = asked.query([session.to_string()])?;
        while let Some(row) = rows.next()? {
            if web::typed_links(&row.get::<_, String>(0)?).next().is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub(crate) fn browsed(&self, run: RunId) -> Result<Browsed, StorageError> {
        browsed(&self.connection, run)
    }

    pub(crate) fn sent_context(
        &self,
        run: RunId,
    ) -> Result<(Vec<String>, Vec<String>), StorageError> {
        sent_context(&self.connection, run)
    }
}

fn sent_context(
    connection: &Connection,
    run: RunId,
) -> Result<(Vec<String>, Vec<String>), StorageError> {
    let seen = format!(
        "{ROOT}, top (session) AS (SELECT r.session_id FROM runs r JOIN up ON up.id = r.id
                 WHERE up.parent IS NULL),
             seen (id) AS (SELECT id FROM tree
                 UNION SELECT r.id FROM runs r JOIN top ON r.session_id = top.session)"
    );
    let mut read = Vec::new();
    let mut held = 0;
    let mut texts = connection.prepare_cached(&format!(
        "{seen}
             SELECT json_extract(o.outcome_json, '$') FROM seen
             JOIN tasks k ON k.run_id = seen.id JOIN tool_operations o ON o.task_id = k.id
             WHERE o.tool IN ('read_file', 'search_files', 'delegate', 'run_command')
                 AND o.status IN ('succeeded', 'failed')
             UNION ALL SELECT json_extract(c.ran_json, '$.output') FROM seen
             JOIN task_checks c ON c.run_id = seen.id
             UNION ALL SELECT json_extract(a.value, '$.content') FROM seen
             JOIN runs r ON r.id = seen.id, json_each(r.attached) a"
    ))?;
    let mut rows = texts.query([run.to_string()])?;
    while held < CORPUS
        && let Some(row) = rows.next()?
    {
        if let Some(text) = row.get::<_, Option<String>>(0)? {
            held += text.len();
            read.push(text);
        }
    }
    let typed = connection
        .prepare_cached(&format!(
            "{seen} SELECT r.input FROM seen JOIN runs r ON r.id = seen.id
                 JOIN sessions s ON s.id = r.session_id
                 WHERE r.parent_run IS NULL AND s.delegated = 0"
        ))?
        .query_map([run.to_string()], |row| row.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((read, typed))
}

fn asked_links(connection: &Connection, run: RunId) -> Result<Vec<String>, StorageError> {
    let asked: Option<String> = connection
        .prepare_cached(&format!(
            "{ROOT} SELECT r.input FROM runs r JOIN up ON up.id = r.id
             WHERE up.parent IS NULL"
        ))?
        .query_row([run.to_string()], |row| row.get(0))
        .optional()?;
    Ok(asked
        .iter()
        .flat_map(|text| web::typed_links(text))
        .collect())
}

pub(super) fn browsed(connection: &Connection, run: RunId) -> Result<Browsed, StorageError> {
    let mut browsed = Browsed::default();
    browsed.given.extend(asked_links(connection, run)?);
    let mut statement = connection.prepare_cached(&format!(
        "{ROOT} SELECT o.tool, o.status, o.outcome_json FROM tree
         JOIN tasks k ON k.run_id = tree.id JOIN tool_operations o ON o.task_id = k.id
         WHERE o.tool IN ('web_search', 'web_fetch')"
    ))?;
    let mut rows = statement.query([run.to_string()])?;
    while let Some(row) = rows.next()? {
        if row.get::<_, String>(0)? == "web_fetch" {
            browsed.pages += 1;
            continue;
        }
        browsed.searches += 1;
        if row.get::<_, String>(1)? != "succeeded" {
            continue;
        }
        let output: String = serde_json::from_str(&row.get::<_, String>(2)?)?;
        browsed
            .given
            .extend(web::offered_links(&output).filter_map(web::same));
    }
    let mut answered = connection.prepare_cached(&format!(
        "{ROOT} SELECT p.status, p.target FROM tree
         JOIN approvals p ON p.run_id = tree.id
         JOIN tool_operations o ON o.id = p.operation_id
         WHERE o.tool = 'web_fetch' AND p.kind = 'permission' AND p.target IS NOT NULL"
    ))?;
    let mut rows = answered.query([run.to_string()])?;
    while let Some(row) = rows.next()? {
        let status: String = row.get(0)?;
        let target: String = row.get(1)?;
        match (status.as_str(), target.strip_prefix(SITE)) {
            ("allowed", Some(site)) => browsed.sites.insert(site.to_owned()),
            ("allowed", None) => web::same(&target).is_some_and(|a| browsed.allowed.insert(a)),
            ("denied", _) => web::same(&target).is_some_and(|a| browsed.refused.insert(a)),
            _ => false,
        };
    }
    Ok(browsed)
}

pub(super) fn unknown(
    tx: &Connection,
    run: RunId,
    operation: &str,
) -> Result<Option<(String, bool)>, StorageError> {
    let address: Option<String> = tx.query_row(
        "SELECT json_extract(arguments_json, '$.url') FROM tool_operations WHERE id = ?1",
        [operation],
        |row| row.get(0),
    )?;
    let Some(address) = address.filter(|address| web::same(address).is_some()) else {
        return Ok(None);
    };
    let browsed = browsed(tx, run)?;
    if browsed.allows(&address) {
        return Ok(None);
    }
    let (read, typed) = sent_context(tx, run)?;
    let out = Outgoing {
        text: &address,
        search: false,
        given: false,
        keys: &[],
        read: &read,
        typed: &typed,
    };
    let held = guard::refusal(&out, |_| false).is_some();
    let refused = browsed.refuses(&address);
    Ok((!held).then_some((address, refused)))
}
