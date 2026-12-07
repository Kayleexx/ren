//! A dedicated thread owns the connection so SQLite never blocks the async executor.

use super::{Database, StorageError};
use std::{io, thread};
use tokio::sync::{mpsc, oneshot};

type Job = Box<dyn FnOnce(&mut Database) + Send>;

// One connection serializes reads too; add a read pool if latency shows up.
const QUEUE: usize = 128;

#[derive(Clone, Debug)]
pub struct Store {
    jobs: mpsc::Sender<Job>,
}

impl Store {
    pub fn spawn(mut database: Database) -> io::Result<Self> {
        let (jobs, mut queue) = mpsc::channel::<Job>(QUEUE);
        thread::Builder::new()
            .name("storage".to_owned())
            .spawn(move || {
                while let Some(job) = queue.blocking_recv() {
                    job(&mut database);
                }
            })?;
        Ok(Self { jobs })
    }

    /// Runs `operation` on the storage thread. Once queued it completes even if the caller is
    /// cancelled, so every operation must be one atomic, self-guarding step.
    pub async fn call<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&mut Database) -> Result<T, StorageError> + Send + 'static,
    ) -> Result<T, StorageError> {
        let (reply, result) = oneshot::channel();
        let job: Job = Box::new(move |database| {
            // The receiver is gone only if the caller stopped waiting.
            let _ = reply.send(operation(database));
        });
        self.jobs
            .send(job)
            .await
            .map_err(|_| StorageError::Closed)?;
        result.await.map_err(|_| StorageError::Closed)?
    }
}
