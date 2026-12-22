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
    waiting: Option<String>,
    updates: Option<broadcast::Sender<Update>>,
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
            waiting: None,
            updates: None,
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
                Update::Waiting { reason } => live.waiting.clone_from(reason),
                Update::Draft { text } => live.draft.push_str(text),
                Update::DraftDiscarded { .. } => live.draft.clear(),
                Update::Tool { .. } => live.draft.clear(),
                Update::Blocked { .. } | Update::Finished { .. } => {}
            }
            // An error only means nobody is following.
            if let Some(updates) = &live.updates {
                let _ = updates.send(update);
            }
        });
    }

    /// What a new follower missed, and every later update, with no gap between them.
    pub(crate) fn subscribe(&self, run: RunId) -> (Option<Update>, broadcast::Receiver<Update>) {
        self.with(run, |live| {
            let draft = (!live.draft.is_empty()).then(|| Update::Draft {
                text: live.draft.clone(),
            });
            let waiting = live.waiting.clone().map(|reason| Update::Waiting {
                reason: Some(reason),
            });
            let updates = live
                .updates
                .get_or_insert_with(|| broadcast::channel(BACKLOG).0);
            (draft.or(waiting), updates.subscribe())
        })
    }

    pub(crate) fn finish(&self, view: RunView) {
        if let Some(updates) = self.lock().remove(&view.id).and_then(|live| live.updates) {
            let _ = updates.send(Update::Finished { run: view });
        }
    }

    pub(crate) fn cancel(&self, run: RunId) {
        if let Some(live) = self.lock().get(&run) {
            live.cancel.cancel();
        }
    }

    pub(crate) fn runs(&self) -> Vec<RunId> {
        self.lock().keys().copied().collect()
    }

    pub(crate) fn waiting(&self, run: RunId) -> Option<String> {
        self.lock().get(&run).and_then(|live| live.waiting.clone())
    }

    pub(crate) fn forget(&self, run: RunId) {
        self.lock().remove(&run);
    }
}
