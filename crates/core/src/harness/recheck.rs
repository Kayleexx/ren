use super::{Harness, RunError, TOOL_TIMEOUT, changed, output_limit};
use crate::{
    context,
    storage::{Execution, Owner, moved},
};
use protocol::{RunId, Update};

impl Harness<'_> {
    pub(super) fn outdated(&self, run: RunId, reason: &str) {
        let reason = format!("{reason}; refreshing what it affects");
        self.hub.publish(run, Update::DraftDiscarded { reason });
    }

    pub(super) async fn recheck_earlier(&self, execution: &Execution) -> Result<(), RunError> {
        let bytes = context::history_bytes(&execution.config);
        let earlier = self
            .read(execution, move |db, e| db.earlier_observations(e, bytes))
            .await?;
        if earlier.is_empty() {
            return Ok(());
        }
        let limit = output_limit(&execution.config);
        let sandbox = self.files(execution.run).await?;
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let checked: Vec<RunId> = earlier.iter().map(|(run, _)| *run).collect();
        let stale = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                let mut known = std::collections::HashMap::new();
                earlier
                    .into_iter()
                    .filter(|(_, seen)| {
                        seen.iter().any(|observed| {
                            let key = (
                                observed.tool.clone(),
                                observed.arguments.clone(),
                                observed.before.clone(),
                                observed.edited.clone(),
                            );
                            *known
                                .entry(key)
                                .or_insert_with(|| changed(&sandbox, &keys, observed, limit))
                        })
                    })
                    .map(|(run, _)| run)
                    .collect::<Vec<_>>()
            })
            .await
            .unwrap_or(checked);
        if !stale.is_empty() {
            self.read(execution, move |db, e| db.mark_outdated(e, &stale))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn recheck_notes(&self, execution: &Execution) -> Result<(), RunError> {
        let run = execution.run;
        let sources = self
            .read(execution, move |db, _| db.note_sources(run))
            .await?;
        if sources.is_empty() {
            return Ok(());
        }
        let sandbox = self.files(execution.run).await?;
        let changed = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || moved(&sandbox, &sources))
            .await;
        if let Ok(changed) = changed
            && !changed.is_empty()
        {
            self.read(execution, move |db, _| db.set_stale(&changed))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn stale_observations(
        &self,
        execution: &Execution,
    ) -> Result<Vec<Owner>, RunError> {
        let run = execution.run;
        let seen = self
            .read(execution, move |db, _| db.observations(run))
            .await?;
        if seen.is_empty() {
            return Ok(Vec::new());
        }
        let limit = output_limit(&execution.config);
        let sandbox = self.files(execution.run).await?;
        let keys: Vec<String> = self.key.iter().map(|k| k.expose().to_owned()).collect();
        let stale = self
            .governor
            .run_tool(TOOL_TIMEOUT, move || {
                seen.into_iter()
                    .filter(|observed| changed(&sandbox, &keys, observed, limit))
                    .map(|observed| observed.owner)
                    .collect::<Vec<_>>()
            })
            .await;
        Ok(stale.unwrap_or_else(|_| vec![Owner::Request]))
    }
}
