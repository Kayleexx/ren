use super::{Database, StorageError, Tx, parse_id};
use protocol::{
    AgentId, AgentName, Avatar, ErrorKind, EventKind, ModelSettings, WorkspaceId, WorkspaceView,
    state::AgentState,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use std::path::{Path, PathBuf};

const MAIN_PURPOSE: &str = "General assistant.";

impl Database {
    /// Registers `root` or updates its model, and ensures `main` exists, in one transaction.
    pub fn setup(
        &mut self,
        root: &Path,
        model: &ModelSettings,
        make_default: bool,
    ) -> Result<WorkspaceView, StorageError> {
        let root_text = utf8(root)?;
        let model_json = serde_json::to_string(model)?;
        let id = self.write(|tx| {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM workspaces WHERE root = ?1",
                    [root_text],
                    |row| row.get(0),
                )
                .optional()?;
            let id = match existing {
                Some(id) => parse_id(id)?,
                None => {
                    let id = WorkspaceId::new(tx.new_id());
                    tx.execute(
                        "INSERT INTO workspaces (id, root, created_at) VALUES (?1, ?2, ?3)",
                        params![id.to_string(), root_text, tx.now().0],
                    )?;
                    id
                }
            };
            let mut changed = save_model(tx, id, &model_json)?;
            changed |= ensure_main(tx, id)?;
            changed |= set_default(tx, id, make_default)?;
            if changed {
                tx.event(EventKind::WorkspaceConfigured { workspace: id })?;
            }
            Ok(id)
        })?;
        self.workspace(id)
    }

    pub fn resolve(&self, directory: &Path) -> Result<WorkspaceView, StorageError> {
        match chosen(&self.connection, directory)? {
            Some(id) => self.workspace(parse_id(id)?),
            None => Err(StorageError::rejected(
                ErrorKind::NotSetUp,
                format!("{} is not set up in Ren yet", directory.display()),
            )),
        }
    }

    pub fn default_workspace(&self) -> Result<WorkspaceView, StorageError> {
        let id: Option<String> = self
            .connection
            .query_row(
                "SELECT id FROM workspaces WHERE is_default = 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match id {
            Some(id) => self.workspace(parse_id(id)?),
            None => Err(StorageError::rejected(
                ErrorKind::NotSetUp,
                "no project is set up yet",
            )),
        }
    }

    pub fn workspace(&self, id: WorkspaceId) -> Result<WorkspaceView, StorageError> {
        let found = self
            .connection
            .query_row(
                "SELECT w.root, w.is_default, m.model_json,
                     (SELECT command FROM test_commands WHERE workspace_id = w.id),
                     (SELECT service FROM web_search)
                 FROM workspaces w
                 JOIN workspace_models m ON m.workspace_id = w.id
                 WHERE w.id = ?1 ORDER BY m.version DESC LIMIT 1",
                [id.to_string()],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((root, is_default, model, test, search)) = found else {
            return Err(StorageError::rejected(
                ErrorKind::NotSetUp,
                "unknown workspace",
            ));
        };
        let mut statement = self.connection.prepare_cached(
            "SELECT name || ': ' || command FROM test_named WHERE workspace_id = ?1 ORDER BY name",
        )?;
        let also = statement
            .query_map([id.to_string()], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(WorkspaceView {
            id,
            root: root.into(),
            model: serde_json::from_str(&model)?,
            is_default,
            price: protocol::Price::Unknown,
            test,
            also,
            search,
        })
    }
}

fn utf8(path: &Path) -> Result<&str, StorageError> {
    path.to_str().ok_or_else(|| {
        StorageError::rejected(ErrorKind::InvalidInput, "workspace path is not UTF-8")
    })
}

fn save_model(tx: &Tx<'_>, id: WorkspaceId, model_json: &str) -> Result<bool, StorageError> {
    let latest: Option<(u32, String)> = tx
        .query_row(
            "SELECT version, model_json FROM workspace_models
             WHERE workspace_id = ?1 ORDER BY version DESC LIMIT 1",
            [id.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    if latest.as_ref().is_some_and(|(_, json)| json == model_json) {
        return Ok(false);
    }
    let version = latest.map_or(1, |(version, _)| version + 1);
    tx.execute(
        "INSERT INTO workspace_models VALUES (?1, ?2, ?3, ?4)",
        params![id.to_string(), version, model_json, tx.now().0],
    )?;
    Ok(true)
}

fn ensure_main(tx: &Tx<'_>, workspace: WorkspaceId) -> Result<bool, StorageError> {
    let exists: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM agents WHERE workspace_id = ?1 AND name = 'main')",
        [workspace.to_string()],
        |row| row.get(0),
    )?;
    if exists {
        return Ok(false);
    }
    insert_agent(
        tx,
        workspace,
        AgentName::main().as_str(),
        MAIN_PURPOSE,
        None,
        None,
    )?;
    Ok(true)
}

pub(super) fn insert_agent(
    tx: &Tx<'_>,
    workspace: WorkspaceId,
    name: &str,
    purpose: &str,
    request: Option<String>,
    avatar: Option<Avatar>,
) -> Result<AgentId, StorageError> {
    let id = AgentId::new(tx.new_id());
    // The tail of a v7 identifier is random.
    let (_, random) = tx.new_id().as_u64_pair();
    let ready = AgentState::Created.transition(AgentState::Ready)?;
    tx.execute(
        "INSERT INTO agents (id, workspace_id, name, status, created_at, request_id, avatar)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            id.to_string(),
            workspace.to_string(),
            name,
            ready.as_str(),
            tx.now().0,
            request,
            avatar.unwrap_or_else(|| Avatar::pick(random)).bits()
        ],
    )?;
    tx.execute(
        "INSERT INTO agent_config_versions VALUES (?1, 1, ?2, '{}', ?3)",
        params![id.to_string(), purpose, tx.now().0],
    )?;
    tx.event(EventKind::AgentCreated { agent: id })?;
    Ok(id)
}

fn set_default(tx: &Tx<'_>, id: WorkspaceId, requested: bool) -> Result<bool, StorageError> {
    let current: Option<String> = tx
        .query_row(
            "SELECT id FROM workspaces WHERE is_default = 1",
            [],
            |row| row.get(0),
        )
        .optional()?;
    let id = id.to_string();
    if current.as_ref() == Some(&id) || (current.is_some() && !requested) {
        return Ok(false);
    }
    tx.execute(
        "UPDATE workspaces SET is_default = 0 WHERE is_default = 1",
        [],
    )?;
    tx.execute("UPDATE workspaces SET is_default = 1 WHERE id = ?1", [id])?;
    Ok(true)
}

fn chosen(connection: &Connection, directory: &Path) -> Result<Option<String>, StorageError> {
    let mut statement = connection.prepare("SELECT id, root FROM workspaces")?;
    let all = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                PathBuf::from(row.get::<_, String>(1)?),
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let nearest = all
        .into_iter()
        .filter(|(_, root)| directory.starts_with(root))
        .max_by_key(|(_, root)| root.components().count());
    Ok(nearest
        .filter(|(_, root)| !separate_copy(root, directory))
        .map(|(id, _)| id))
}

pub(crate) fn separate_copy(root: &Path, directory: &Path) -> bool {
    root.join(".git").exists()
        && directory
            .ancestors()
            .take_while(|folder| *folder != root)
            .any(|folder| {
                let git = folder.join(".git");
                git.exists() && !submodule(&git)
            })
}

fn submodule(git: &Path) -> bool {
    git.is_file()
        && std::fs::read_to_string(git).is_ok_and(|text| {
            text.trim()
                .strip_prefix("gitdir:")
                .is_some_and(|target| target.contains("/modules/"))
        })
}

impl Database {
    pub fn model_in(path: &Path, directory: &Path) -> Result<Option<ModelSettings>, StorageError> {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        connection.busy_timeout(super::BUSY_TIMEOUT)?;
        let Some(id) = chosen(&connection, directory)? else {
            return Ok(None);
        };
        let model: String = connection.query_row(
            "SELECT model_json FROM workspace_models WHERE workspace_id = ?1
             ORDER BY version DESC LIMIT 1",
            [id],
            |row| row.get(0),
        )?;
        Ok(Some(serde_json::from_str(&model)?))
    }
}
