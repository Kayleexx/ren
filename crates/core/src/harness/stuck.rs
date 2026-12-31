use super::{Harness, RunError};
use crate::{
    check::{Limits, Ran},
    storage::Execution,
};
use tokio::time::Instant;

pub(super) struct Clock {
    since: Instant,
    passing: u32,
    failing: Option<u32>,
}

impl Clock {
    pub(super) fn new() -> Self {
        Self {
            since: Instant::now(),
            passing: 0,
            failing: None,
        }
    }

    pub(super) fn restart(&mut self) {
        self.since = Instant::now();
    }

    fn moved(&mut self, ran: &Ran) -> bool {
        let Some(tests) = ran.tests else {
            return false;
        };
        let failing = u32::try_from(ran.failed.len()).unwrap_or(u32::MAX);
        let passing = tests.saturating_sub(failing);
        let moved = passing > self.passing || self.failing.is_some_and(|was| failing < was);
        self.passing = self.passing.max(passing);
        self.failing = Some(self.failing.map_or(failing, |was| was.min(failing)));
        moved
    }
}

impl Harness<'_> {
    pub(super) async fn overdue(
        &self,
        execution: &Execution,
        clock: &mut Clock,
    ) -> Result<Option<String>, RunError> {
        if clock.since.elapsed() < self.stuck_after {
            return Ok(None);
        }
        let found = self.found_command(execution);
        let due = self
            .read(execution, move |db, e| db.check_due(e, found.as_deref()))
            .await?;
        if let Some(due) = due
            && let Some(command) = &due.command
        {
            if clock.failing.is_none()
                && let Some(before) = &due.before
            {
                clock.moved(before);
            }
            let why = "seeing if more tests pass than before";
            let time = Limits::default().time;
            let ran = self.run_check(execution, command, why, &[], time).await;
            if clock.moved(&ran) {
                clock.restart();
                return Ok(None);
            }
        }
        let minutes = self.stuck_after.as_secs() / 60;
        Ok(Some(format!("no new test passed for {minutes} minutes")))
    }
}
