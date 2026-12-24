use super::{Database, StorageError};
use crate::web;
use protocol::RunId;
use rusqlite::{OptionalExtension, params};
use std::collections::HashSet;

#[derive(Debug, Default)]
pub(crate) struct Browsed {
    pub(crate) links: HashSet<String>,
    pub(crate) searches: usize,
    pub(crate) pages: usize,
}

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
        let asked: Option<String> = self
            .connection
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

    pub(crate) fn browsed(&self, run: RunId) -> Result<Browsed, StorageError> {
        let mut browsed = Browsed::default();
        browsed.links.extend(self.asked_links(run)?);
        let mut statement = self.connection.prepare_cached(&format!(
            "{ROOT} SELECT o.tool, o.status, o.outcome_json FROM tree
             JOIN tasks k ON k.run_id = tree.id JOIN tool_operations o ON o.task_id = k.id
             WHERE o.tool IN ('web_search', 'web_fetch')"
        ))?;
        let mut rows = statement.query([run.to_string()])?;
        while let Some(row) = rows.next()? {
            let page = row.get::<_, String>(0)? == "web_fetch";
            if page {
                browsed.pages += 1;
            } else {
                browsed.searches += 1;
            }
            if row.get::<_, String>(1)? != "succeeded" {
                continue;
            }
            let output: String = serde_json::from_str(&row.get::<_, String>(2)?)?;
            browsed
                .links
                .extend(web::offered_links(&output, page).filter_map(web::same));
        }
        Ok(browsed)
    }
}
