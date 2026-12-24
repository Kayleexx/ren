use super::{Database, StorageError, Tx};
use crate::tool;
use protocol::{Permission, PermissionView, RunId};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::{Path, PathBuf};

pub(super) const PREFIX: &str = "folder:";

pub(super) fn key(folder: &str) -> String {
    format!("{PREFIX}{folder}")
}

pub(super) fn wanted(tx: &Tx<'_>, operation: &str) -> Result<Option<String>, StorageError> {
    let (arguments, config): (String, String) = tx.query_row(
        "SELECT o.arguments_json, r.config_json FROM tool_operations o
         JOIN tasks t ON t.id = o.task_id JOIN runs r ON r.id = t.run_id
         WHERE o.id = ?1 AND o.tool IN ('list_files', 'read_file', 'search_files')
         UNION ALL SELECT '{}', '{}' LIMIT 1",
        [operation],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let config: serde_json::Value = serde_json::from_str(&config)?;
    Ok(config
        .get("root")
        .and_then(|root| root.as_str())
        .and_then(|root| tool::outside(Path::new(root), &arguments)))
}

pub(super) fn rules(
    connection: &Connection,
    agent: &str,
) -> Result<Vec<(String, Permission)>, StorageError> {
    let mut statement = connection.prepare_cached(
        "SELECT tool, permission FROM grants
         WHERE agent_id = ?1 AND substr(tool, 1, 7) = 'folder:' ORDER BY tool",
    )?;
    let found = statement
        .query_map([agent], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    found
        .into_iter()
        .map(|(tool, permission)| {
            let permission =
                Permission::parse(&permission).ok_or(StorageError::Value(permission))?;
            Ok((tool, permission))
        })
        .collect()
}

pub(super) fn rule(
    connection: &Connection,
    agent: &str,
    folder: &str,
) -> Result<Option<(String, Permission)>, StorageError> {
    let mut covering: Vec<(String, Permission)> = rules(connection, agent)?
        .into_iter()
        .filter(|(tool, _)| Path::new(folder).starts_with(&tool[PREFIX.len()..]))
        .collect();
    covering.sort_by_key(|(tool, permission)| (*permission == Permission::Deny, tool.len()));
    Ok(covering.pop())
}

pub(super) fn listed(
    connection: &Connection,
    agent: &str,
) -> Result<Vec<PermissionView>, StorageError> {
    Ok(rules(connection, agent)?
        .into_iter()
        .map(|(tool, permission)| PermissionView { tool, permission })
        .collect())
}

pub(super) fn named(tx: &Tx<'_>, run: RunId, folder: &str) -> Result<bool, StorageError> {
    let typed: Option<(String, String)> = tx
        .query_row(
            "SELECT r.input, r.config_json FROM runs r JOIN sessions s ON s.id = r.session_id
             WHERE r.id = ?1 AND r.parent_run IS NULL AND s.delegated = 0",
            [run.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((input, config)) = typed else {
        return Ok(false);
    };
    let config: serde_json::Value = serde_json::from_str(&config)?;
    let root = Path::new(config["root"].as_str().unwrap_or("/"));
    Ok({
        input
            .split_whitespace()
            .map(|word| word.trim_matches(|c| "\"'`()[]<>,;:!?".contains(c)))
            .map(|word| word.trim_end_matches('.'))
            .filter(|word| {
                ["/", "~/", "../"]
                    .iter()
                    .any(|start| word.starts_with(start))
            })
            .filter_map(|word| tool::folder_of(&tool::full(root, word)))
            .any(|named| Path::new(folder).starts_with(named))
    })
}

pub(super) fn allowed_in_task(tx: &Tx<'_>, run: RunId, folder: &str) -> Result<bool, StorageError> {
    let mut allowed = tx.prepare_cached(
        "WITH RECURSIVE up (id, parent) AS (SELECT id, parent_run FROM runs WHERE id = ?1
             UNION ALL SELECT r.id, r.parent_run FROM runs r JOIN up ON r.id = up.parent),
         tree (id) AS (SELECT id FROM up WHERE parent IS NULL
             UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
         SELECT o.arguments_json, r.config_json FROM tree
         JOIN runs r ON r.id = tree.id JOIN approvals p ON p.run_id = r.id
         JOIN tool_operations o ON o.id = p.operation_id
         WHERE p.status = 'allowed' AND p.kind = 'permission'
           AND o.tool IN ('list_files', 'read_file', 'search_files')",
    )?;
    let asked = allowed
        .query_map([run.to_string()], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (arguments, config) in asked {
        let config: serde_json::Value = serde_json::from_str(&config)?;
        let root = config.get("root").and_then(|root| root.as_str());
        let held = root.and_then(|root| tool::outside(Path::new(root), &arguments));
        if held.is_some_and(|held| Path::new(folder).starts_with(held)) {
            return Ok(true);
        }
    }
    Ok(false)
}

impl Database {
    pub fn folders_of(&self, run: RunId) -> Result<Vec<PathBuf>, StorageError> {
        const TREE: &str = "WITH RECURSIVE tree (id) AS (SELECT ?1
            UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)";
        let mut grants = self.connection.prepare_cached(&format!(
            "{TREE} SELECT DISTINCT g.tool, g.permission FROM tree
             JOIN runs r ON r.id = tree.id JOIN sessions s ON s.id = r.session_id
             JOIN grants g ON g.agent_id = s.agent_id
             WHERE substr(g.tool, 1, 7) = 'folder:'"
        ))?;
        let rules = grants
            .query_map(params![run.to_string()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let denied: Vec<&str> = rules
            .iter()
            .filter(|(_, permission)| permission == "deny")
            .map(|(tool, _)| &tool[PREFIX.len()..])
            .collect();
        let mut once = self.connection.prepare_cached(&format!(
            "{TREE} SELECT o.arguments_json, r.config_json FROM tree
             JOIN runs r ON r.id = tree.id JOIN approvals p ON p.run_id = r.id
             JOIN tool_operations o ON o.id = p.operation_id
             WHERE p.status = 'allowed' AND p.kind = 'permission'
               AND o.tool IN ('list_files', 'read_file', 'search_files')"
        ))?;
        let asked = once
            .query_map(params![run.to_string()], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut folders: Vec<PathBuf> = rules
            .iter()
            .filter(|(_, permission)| permission == "allow")
            .map(|(tool, _)| PathBuf::from(&tool[PREFIX.len()..]))
            .collect();
        for (arguments, config) in asked {
            let config: serde_json::Value = serde_json::from_str(&config)?;
            let root = config.get("root").and_then(|root| root.as_str());
            folders.extend(
                root.and_then(|root| tool::outside(Path::new(root), &arguments))
                    .map(PathBuf::from),
            );
        }
        folders.retain(|folder| !denied.iter().any(|no| folder.starts_with(no)));
        folders.sort_by_key(|folder| std::cmp::Reverse(folder.as_os_str().len()));
        Ok(folders)
    }
}
