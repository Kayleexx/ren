use super::{Database, StorageError, parse_id, workspaces::insert_agent};
use protocol::{
    AgentName, AgentView, Avatar, ErrorKind, Purpose, RequestId, WorkspaceId, state::AgentState,
};
use rusqlite::{OptionalExtension, params};

const SELECT: &str = "SELECT a.id, a.name, c.purpose, a.status, a.avatar FROM agents a
    JOIN agent_config_versions c ON c.agent_id = a.id AND c.version =
        (SELECT max(version) FROM agent_config_versions WHERE agent_id = a.id)
    WHERE a.workspace_id = ?1";

const LISTED_PURPOSE_BYTES: usize = 400 * 1024;

impl Database {
    /// Creates an agent. Repeating the same request returns the agent it already created.
    pub fn create_agent(
        &mut self,
        workspace: WorkspaceId,
        name: &AgentName,
        purpose: &Purpose,
        request: RequestId,
    ) -> Result<AgentView, StorageError> {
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
            )?;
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
            agents.push(AgentView {
                id: parse_id(row.get(0)?)?,
                name,
                purpose: row.get(2)?,
                status: AgentState::parse(&status).ok_or(StorageError::Value(status))?,
                avatar,
            });
        }
        Ok(agents)
    }
}
