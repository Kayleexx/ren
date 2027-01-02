use super::{Database, StorageError, parse_id, policy::permission_of, workspaces::insert_agent};
use crate::tool::Tool;
use protocol::{
    AgentName, AgentView, Avatar, ErrorKind, EventKind, OwnModel, Purpose, RequestId, WorkspaceId,
    state::AgentState,
};
use rusqlite::{OptionalExtension, params};

const SELECT: &str = "SELECT a.id, a.name, c.purpose, a.status, a.avatar, c.version, c.config_json
    FROM agents a
    JOIN agent_config_versions c ON c.agent_id = a.id AND c.version =
        (SELECT max(version) FROM agent_config_versions WHERE agent_id = a.id)
    WHERE a.workspace_id = ?1";

const LISTED_PURPOSE_BYTES: usize = 400 * 1024;

impl Database {
    pub fn set_agent_model(
        &mut self,
        workspace: WorkspaceId,
        name: &AgentName,
        model: Option<&OwnModel>,
    ) -> Result<AgentView, StorageError> {
        let agent = self.agent(workspace, name)?;
        if name.is_main() {
            return Err(StorageError::rejected(
                ErrorKind::InvalidInput,
                "`main` uses the workspace model; change that instead",
            ));
        }
        if let Some(model) = model {
            model
                .settings
                .validate()
                .map_err(|reason| StorageError::rejected(ErrorKind::InvalidInput, reason))?;
        }
        if agent.model.as_ref() != model {
            self.write(|tx| {
                tx.execute(
                    "INSERT INTO agent_config_versions
                     SELECT agent_id, version + 1, purpose,
                         CASE WHEN ?2 IS NULL THEN json_remove(config_json, '$.model')
                              ELSE json_set(config_json, '$.model', json(?2)) END, ?3
                     FROM agent_config_versions WHERE agent_id = ?1
                     ORDER BY version DESC LIMIT 1",
                    params![
                        agent.id.to_string(),
                        model.map(serde_json::to_string).transpose()?,
                        tx.now().0
                    ],
                )?;
                tx.event(EventKind::AgentEdited { agent: agent.id })?;
                Ok(())
            })?;
        }
        self.agent(workspace, name)
    }

    /// Creates an agent. Repeating the same request returns the agent it already created.
    #[cfg(test)]
    pub fn create_agent(
        &mut self,
        workspace: WorkspaceId,
        name: &AgentName,
        purpose: &Purpose,
        request: RequestId,
    ) -> Result<AgentView, StorageError> {
        self.create_agent_as(workspace, name, purpose, None, request)
    }

    pub fn create_agent_as(
        &mut self,
        workspace: WorkspaceId,
        name: &AgentName,
        purpose: &Purpose,
        avatar: Option<Avatar>,
        request: RequestId,
    ) -> Result<AgentView, StorageError> {
        usable(avatar)?;
        self.workspace(workspace)?;
        self.write(|tx| {
            let repeated: Option<String> = tx
                .query_row(
                    "SELECT name FROM agents WHERE request_id = ?1 AND workspace_id = ?2",
                    params![request.to_string(), workspace.to_string()],
                    |row| row.get(0),
                )
                .optional()?;
            if repeated.is_some_and(|existing| existing == name.as_str()) {
                return Ok(());
            }
            if name.is_main() {
                return Err(StorageError::rejected(
                    ErrorKind::DuplicateName,
                    "`main` is reserved for the default agent",
                ));
            }
            let taken: bool = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM agents WHERE workspace_id = ?1 AND name = ?2)",
                params![workspace.to_string(), name.as_str()],
                |row| row.get(0),
            )?;
            if taken {
                return Err(StorageError::rejected(
                    ErrorKind::DuplicateName,
                    format!("an agent named `{name}` already exists"),
                ));
            }
            insert_agent(
                tx,
                workspace,
                name.as_str(),
                purpose.as_str(),
                Some(request.to_string()),
                avatar,
            )?;
            Ok(())
        })?;
        self.agent(workspace, name)
    }

    pub fn edit_agent(
        &mut self,
        workspace: WorkspaceId,
        name: &AgentName,
        purpose: Option<&Purpose>,
        expected: u32,
        avatar: Option<Avatar>,
    ) -> Result<AgentView, StorageError> {
        usable(avatar)?;
        self.write(|tx| {
            let (id, stored, version, current): (String, u32, u32, String) = tx
                .query_row(
                    "SELECT a.id, a.avatar, c.version, c.purpose FROM agents a
                     JOIN agent_config_versions c ON c.agent_id = a.id AND c.version =
                         (SELECT max(version) FROM agent_config_versions WHERE agent_id = a.id)
                     WHERE a.workspace_id = ?1 AND a.name = ?2 COLLATE NOCASE",
                    params![workspace.to_string(), name.as_str()],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?
                .ok_or_else(|| {
                    StorageError::rejected(ErrorKind::UnknownAgent, format!("no agent `{name}`"))
                })?;
            let purpose = purpose.filter(|new| new.as_str() != current);
            if purpose.is_some() && expected != version {
                return Err(StorageError::rejected(
                    ErrorKind::Conflict,
                    format!("@{name} changed meanwhile; look again before saving"),
                ));
            }
            let avatar = avatar.filter(|new| new.bits() != stored);
            if avatar.is_some() && name.is_main() {
                return Err(StorageError::rejected(
                    ErrorKind::InvalidInput,
                    "`main` always looks like Ren",
                ));
            }
            if let Some(avatar) = avatar {
                tx.execute(
                    "UPDATE agents SET avatar = ?2 WHERE id = ?1",
                    params![id, avatar.bits()],
                )?;
            }
            if let Some(purpose) = purpose {
                tx.execute(
                    "INSERT INTO agent_config_versions VALUES (?1, ?2, ?3, (SELECT config_json FROM agent_config_versions
                         WHERE agent_id = ?1 AND version = ?2 - 1), ?4)",
                    params![id, version + 1, purpose.as_str(), tx.now().0],
                )?;
            }
            if purpose.is_some() || avatar.is_some() {
                tx.event(EventKind::AgentEdited {
                    agent: parse_id(id)?,
                })?;
            }
            Ok(())
        })?;
        self.agent(workspace, name)
    }

    pub fn list_agents(&self, workspace: WorkspaceId) -> Result<Vec<AgentView>, StorageError> {
        let mut agents = self.select_agents(workspace, None)?;
        let total: usize = agents.iter().map(|agent| agent.purpose.len()).sum();
        if total > LISTED_PURPOSE_BYTES {
            let share = LISTED_PURPOSE_BYTES / agents.len();
            for agent in &mut agents {
                if agent.purpose.len() > share {
                    let end = agent.purpose.floor_char_boundary(share);
                    agent.purpose.truncate(end);
                    agent.purpose.push('…');
                }
            }
        }
        Ok(agents)
    }

    /// Case-insensitive lookup by name.
    pub fn agent(
        &self,
        workspace: WorkspaceId,
        name: &AgentName,
    ) -> Result<AgentView, StorageError> {
        self.select_agents(workspace, Some(name))?
            .pop()
            .ok_or_else(|| {
                StorageError::rejected(ErrorKind::UnknownAgent, format!("no agent named `{name}`"))
            })
    }

    fn select_agents(
        &self,
        workspace: WorkspaceId,
        named: Option<&AgentName>,
    ) -> Result<Vec<AgentView>, StorageError> {
        let filter = if named.is_some() {
            "AND a.name = ?2"
        } else {
            "AND ?2 IS NULL"
        };
        let mut statement = self
            .connection
            .prepare_cached(&format!("{SELECT} {filter} ORDER BY a.rowid"))?;
        let mut rows =
            statement.query(params![workspace.to_string(), named.map(AgentName::as_str)])?;
        let mut agents = Vec::new();
        while let Some(row) = rows.next()? {
            let name: String = row.get(1)?;
            let status: String = row.get(3)?;
            let name = AgentName::try_from(name.clone()).map_err(|_| StorageError::Value(name))?;
            let avatar = if name.is_main() {
                Avatar::MAIN
            } else {
                Avatar::from_bits(row.get(4)?)
            };
            let id: String = row.get(0)?;
            agents.push(AgentView {
                edits: permission_of(&self.connection, &id, Tool::EditFiles.name())?,
                bypassed: false,
                price: protocol::Price::Unknown,
                id: parse_id(id)?,
                name,
                purpose: row.get(2)?,
                status: AgentState::parse(&status).ok_or(StorageError::Value(status))?,
                avatar,
                version: row.get(5)?,
                model: own(&row.get::<_, String>(6)?)?,
            });
        }
        Ok(agents)
    }
}

fn own(config: &str) -> Result<Option<OwnModel>, StorageError> {
    let mut config: serde_json::Value = serde_json::from_str(config)?;
    match config["model"].take() {
        serde_json::Value::Null => Ok(None),
        model => Ok(Some(serde_json::from_value(model)?)),
    }
}

pub(super) fn own_model(
    connection: &rusqlite::Connection,
    agent: &str,
) -> Result<Option<OwnModel>, StorageError> {
    let config: Option<String> = connection
        .prepare_cached(
            "SELECT config_json FROM agent_config_versions WHERE agent_id = ?1
             ORDER BY version DESC LIMIT 1",
        )?
        .query_row([agent], |row| row.get(0))
        .optional()?;
    config.as_deref().map_or(Ok(None), own)
}

fn usable(avatar: Option<Avatar>) -> Result<(), StorageError> {
    if avatar.is_some_and(|avatar| !avatar.valid()) {
        return Err(StorageError::rejected(
            ErrorKind::InvalidInput,
            "there is no such creature",
        ));
    }
    Ok(())
}
