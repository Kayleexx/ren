//! In-memory progress of unfinished runs. Never authoritative: storage is.

use crate::storage::{Store, Written};
use protocol::{InvocationId, RunId, RunView, Update};
use std::{
    collections::HashMap,
    sync::{Mutex, MutexGuard, PoisonError},
};
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;

/// A slow follower beyond this is resynchronized instead of slowing the run.
const BACKLOG: usize = 256;

const GAP: &str = "\n\n";

#[derive(Debug)]
struct Reply {
    invocation: InvocationId,
    from: usize,
    saved: usize,
    ended: bool,
}

#[derive(Debug)]
struct Live {
    draft: String,
    reply: Option<Reply>,
    gap: bool,
    waiting: Option<String>,
    updates: Option<broadcast::Sender<Update>>,
    cancel: CancellationToken,
}

#[derive(Debug)]
pub(crate) struct Hub {
    runs: Mutex<HashMap<RunId, Live>>,
    shutdown: CancellationToken,
    pub(crate) written: Notify,
    saving: tokio::sync::Mutex<()>,
}

impl Hub {
    pub(crate) fn new(shutdown: CancellationToken) -> Self {
        Self {
            runs: Mutex::default(),
            shutdown,
            written: Notify::new(),
            saving: tokio::sync::Mutex::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<RunId, Live>> {
        // No invariant spans a panic here, so a poisoned map is still usable.
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn with<T>(&self, run: RunId, action: impl FnOnce(&mut Live) -> T) -> T {
        action(self.lock().entry(run).or_insert_with(|| Live {
            draft: String::new(),
            reply: None,
            gap: false,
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
                Update::Draft { text } => {
                    if std::mem::take(&mut live.gap) && !live.draft.is_empty() {
                        live.draft.push_str(GAP);
                        if let Some(reply) = &mut live.reply {
                            reply.from += GAP.len();
                        }
                        if let Some(updates) = &live.updates {
                            let text = GAP.to_owned();
                            let _ = updates.send(Update::Draft { text });
                        }
                    }
                    live.draft.push_str(text);
                    self.written.notify_one();
                }
                Update::DraftDiscarded { .. } | Update::Tool { .. } => {
                    live.draft.clear();
                    live.reply = None;
                }
                Update::Blocked { .. } | Update::Finished { .. } => {}
            }
            // An error only means nobody is following.
            if let Some(updates) = &live.updates {
                let _ = updates.send(update);
            }
        });
    }

    pub(crate) fn start_over(&self, run: RunId) {
        let half = |live: &mut Live| {
            !live.draft.is_empty() && live.reply.as_ref().is_some_and(|reply| !reply.ended)
        };
        if self.with(run, half) {
            let reason = "writing that reply again".to_owned();
            self.publish(run, Update::DraftDiscarded { reason });
        }
    }

    pub(crate) fn end_reply(&self, run: RunId) {
        self.with(run, |live| {
            if let Some(reply) = &mut live.reply {
                reply.ended = true;
            }
        });
    }

    pub(crate) fn begin_reply(&self, run: RunId, invocation: InvocationId) {
        self.with(run, |live| {
            live.gap |= live.reply.as_ref().is_some_and(|reply| reply.ended);
            live.reply = Some(Reply {
                invocation,
                from: live.draft.len(),
                saved: 0,
                ended: false,
            });
        });
    }

    pub(crate) async fn save(&self, store: &Store) {
        let _one = self.saving.lock().await;
        let written = self.unsaved();
        if written.is_empty() {
            return;
        }
        if let Err(error) = store.call(move |db| db.save_replies(&written)).await {
            tracing::warn!(%error, "could not save an unfinished reply");
        }
    }

    fn unsaved(&self) -> Vec<Written> {
        let mut runs = self.lock();
        let parts = runs.iter_mut().filter_map(|(run, live)| {
            let reply = live.reply.as_mut()?;
            let text = live.draft.get(reply.from + reply.saved..)?;
            if text.is_empty() {
                return None;
            }
            let part = Written {
                run: *run,
                invocation: reply.invocation,
                at: reply.saved,
                text: text.to_owned(),
            };
            reply.saved += text.len();
            Some(part)
        });
        parts.collect()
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
            let _ = updates.send(Update::Finished {
                run: Box::new(view),
            });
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

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn a_task_that_starts_over_does_not_keep_half_an_answer() {
        let hub = Hub::new(CancellationToken::new());
        let run = RunId::new(Uuid::from_u128(1));
        let text = "half an answer".to_owned();
        hub.begin_reply(run, InvocationId::new(Uuid::from_u128(2)));
        hub.publish(run, Update::Draft { text });
        hub.start_over(run);
        assert_eq!(hub.with(run, |live| live.draft.clone()), "");
        let text = "a whole answer".to_owned();
        hub.begin_reply(run, InvocationId::new(Uuid::from_u128(3)));
        hub.publish(run, Update::Draft { text });
        hub.end_reply(run);
        hub.start_over(run);
        assert_eq!(hub.with(run, |live| live.draft.clone()), "a whole answer");
        for quiet in [4, 5] {
            hub.begin_reply(run, InvocationId::new(Uuid::from_u128(quiet)));
            hub.end_reply(run);
        }
        assert_eq!(hub.with(run, |live| live.draft.clone()), "a whole answer");
        hub.begin_reply(run, InvocationId::new(Uuid::from_u128(6)));
        let text = "the next".to_owned();
        hub.publish(run, Update::Draft { text });
        let shown = hub.with(run, |live| live.draft.clone());
        assert_eq!(shown, "a whole answer\n\nthe next");
    }
}
