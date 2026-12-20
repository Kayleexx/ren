use super::{Harness, RunError, TOOL_TIMEOUT, changed, output_limit};
use crate::{
    model::ToolCall,
    storage::Execution,
    tool::{self, Tool},
};
use protocol::OperationId;

impl Harness<'_> {
    pub(super) async fn check_requirements(&self, execution: &Execution) -> Result<(), RunError> {
        let wanted = self.read(execution, |db, e| db.wanted_checks(e)).await?;
        if wanted.is_empty() {
            return Ok(());
        }
        let sandbox = self.sandbox.clone();
        let limit = output_limit(execution);
        let results = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                wanted
                    .into_iter()
                    .map(|(id, path, contains)| {
                        let call = ToolCall {
                            id: String::new(),
                            name: Tool::SearchFiles.name().to_owned(),
                            arguments: serde_json::json!({ "query": contains, "path": path }),
                            origin: None,
                            extra: None,
                        };
                        let found = tool::execute(&sandbox, &call, limit).is_ok_and(|output| {
                            output.lines().any(|line| line.contains(&contains))
                        });
                        (id, found)
                    })
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or_default();
        self.read(execution, move |db, e| db.record_checks(e, &results))
            .await?;
        Ok(())
    }

    pub(super) async fn reused(
        &self,
        execution: &Execution,
        operation: OperationId,
        call: &ToolCall,
        request: &tool::Delegation,
    ) -> Result<bool, RunError> {
        let (agent, task) = (request.agent.clone(), request.task.clone());
        let found = self
            .read(execution, move |db, e| db.reusable_report(e, &agent, &task))
            .await?;
        let Some((child, seen)) = found else {
            return Ok(false);
        };
        let limit = output_limit(execution);
        let sandbox = self.sandbox.clone();
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let holds = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                !seen
                    .iter()
                    .any(|observed| changed(&sandbox, &keys, observed, limit))
            })
            .await
            .unwrap_or(false);
        if !holds {
            return Ok(false);
        }
        let (agent, task, id) = (request.agent.clone(), request.task.clone(), call.id.clone());
        Ok(self
            .read(execution, move |db, e| {
                db.reuse_report(e, operation, &id, child, &agent, &task)
            })
            .await?)
    }
}
