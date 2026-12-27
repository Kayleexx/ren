use super::{Harness, RunError};
use crate::{
    check::{self, Limits, Place, Ran},
    model::ModelResponse,
    storage::Execution,
    tool,
};
use protocol::{InvocationId, ToolStatus, Update};
use std::path::PathBuf;

impl Harness<'_> {
    async fn run_check(&self, execution: &Execution, command: &str, why: &str) -> Ran {
        let status = |reason| {
            self.hub.publish(execution.run, Update::Waiting { reason });
        };
        status(Some(why.to_owned()));
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let place = Place {
            project: &execution.config.root,
            data_dir: self.sandbox.data_dir(),
            home: home.as_deref(),
        };
        let mut ran = check::run(command, place, Limits::default()).await;
        ran.output = self.clean(&tool::hidden(&ran.output));
        status(None);
        ran
    }

    pub(super) async fn baseline(&self, execution: &Execution) -> Result<(), RunError> {
        let Some(command) = self.read(execution, |db, e| db.baseline_due(e)).await? else {
            return Ok(());
        };
        let why = "running your tests before the first change";
        let ran = self.run_check(execution, &command, why).await;
        self.read(execution, move |db, e| {
            db.record_baseline(e, &command, &ran)
        })
        .await?;
        Ok(())
    }

    pub(super) async fn test(
        &self,
        execution: &Execution,
        invocation: InvocationId,
        response: &ModelResponse,
    ) -> Result<bool, RunError> {
        let Some(due) = self.read(execution, |db, e| db.check_due(e)).await? else {
            return Ok(false);
        };
        let ran = self
            .run_check(execution, &due.command, "running your tests")
            .await;
        let changed = check::changed_tests(&due.edits, &due.command);
        let mut view = check::verdict(&due.command, due.before.as_ref(), &ran, changed);
        match due.tries {
            0 => {}
            1 => view.said.push_str(", after one failure was sent back"),
            n => view
                .said
                .push_str(&format!(", after {n} failures were sent back")),
        }
        let written = due.written;
        if due.tries >= check::retries(due.before.as_ref(), &view, &ran) {
            self.read(execution, move |db, e| {
                db.record_task_check(e, written, &view, &ran)
            })
            .await?;
            return Ok(false);
        }
        let told = check::feedback(due.before.as_ref(), &view, &ran);
        self.hub.publish(
            execution.run,
            Update::Tool {
                call: format!("test check, sent back: {}", view.said),
                status: ToolStatus::Failed,
            },
        );
        let response = response.clone();
        self.read(execution, move |db, e| {
            db.check_failed(e, invocation, &response, written, &view, &ran, &told)
        })
        .await?;
        Ok(true)
    }
}
