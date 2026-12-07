//! In-memory progress of unfinished runs. Never authoritative: storage is.

use protocol::{RunId, RunView, Update};
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::sync::broadcast;
use tokio_util::sync::CancellationToken;

/// A slow follower beyond this is resynchronized instead of slowing the run.
const BACKLOG: usize = 256;

#[derive(Debug)]
struct Live {
    draft: String,
    updates: broadcast::Sender<Update>,
    cancel: CancellationToken,
}

#[derive(Debug)]
pub(crate) struct Hub {
    runs: Mutex<HashMap<RunId, Live>>,
    shutdown: CancellationToken,
}

impl Hub {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self {
            runs: Mutex::default(),
            shutdown,
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RunId, Live>> {
        // No invariant spans a panic here, so a poisoned map is still usable.
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with<T>(&self, run: RunId, action: impl FnOnce(&mut Live) -> T) -> T {
        action(self.lock().entry(run).or_insert_with(|| Live {
            draft: String::new(),
            updates: broadcast::channel(BACKLOG).0,
            cancel: self.shutdown.child_token(),
        }))
    }

    /// Cancelled by the user or by daemon shutdown.
    pub(crate) fn token(&self, run: RunId) -> CancellationToken {
        self.with(run, |live| live.cancel.clone())
    }

    pub(crate) fn publish(&self, run: RunId, update: Update) {
        self.with(run, |live| {
            match &update {
                Update::Draft { text } => live.draft.push_str(text),
                Update::DraftDiscarded { .. } => live.draft.clear(),
                Update::Tool { .. } => live.draft.clear(),
                Update::Finished { .. } => {}
            }
            // An error only means nobody is following.
            let _ = live.updates.send(update);
        });
    }

    /// The draft so far and every later update, with no gap between them.
    pub(crate) fn subscribe(&self, run: RunId) -> (String, broadcast::Receiver<Update>) {
        self.with(run, |live| (live.draft.clone(), live.updates.subscribe()))
    }

    pub(crate) fn finish(&self, view: RunView) {
        if let Some(live) = self.lock().remove(&view.id) {
            let _ = live.updates.send(Update::Finished { run: view });
        }
    }

    pub(crate) fn cancel(&self, run: RunId) {
        if let Some(live) = self.lock().get(&run) {
            live.cancel.cancel();
        }
    }

    pub(crate) fn forget(&self, run: RunId) {
        self.lock().remove(&run);
    }
}
