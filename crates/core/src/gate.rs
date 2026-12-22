use crate::secret::Secret;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::{MutexGuard, Semaphore, SemaphorePermit, watch},
    time::{Instant, sleep_until, timeout_at},
};

const LONGEST: Duration = Duration::from_secs(60);
const DOUBLINGS: u32 = 8;

#[derive(Clone, Debug)]
struct Refusal {
    until: Instant,
    count: u32,
    reason: String,
}

impl Refusal {
    fn too_long(&self) -> String {
        let left = self.until.duration_since(Instant::now()).as_secs();
        format!("{}; next try in {left} s", self.reason)
    }
}

#[derive(Debug)]
pub(crate) struct ServerGate {
    slots: Arc<Semaphore>,
    refusal: watch::Sender<Option<Refusal>>,
    turn: tokio::sync::Mutex<()>,
}

#[derive(Debug)]
pub(crate) struct Pass<'a> {
    _slot: SemaphorePermit<'a>,
    _turn: Option<MutexGuard<'a, ()>>,
}

#[derive(Debug, Default)]
pub(crate) struct ServerGates {
    slots: Mutex<HashMap<String, Arc<Semaphore>>>,
    models: Mutex<HashMap<(String, String), Arc<ServerGate>>>,
}

impl ServerGates {
    pub(crate) fn of(
        &self,
        server: &str,
        key: Option<&Secret>,
        model: &str,
        limit: u32,
    ) -> Arc<ServerGate> {
        let account = key.map_or_else(String::new, |key| {
            format!("{:?}", Sha256::digest(key.expose()))
        });
        let account = format!("{server} {account}");
        let slots = Arc::clone(
            crate::agent::lock(&self.slots)
                .entry(account.clone())
                .or_insert_with(|| Arc::new(Semaphore::new(limit as usize))),
        );
        Arc::clone(
            crate::agent::lock(&self.models)
                .entry((account, model.to_owned()))
                .or_insert_with(|| Arc::new(ServerGate::new(slots))),
        )
    }
}

impl ServerGate {
    fn new(slots: Arc<Semaphore>) -> Self {
        Self {
            slots,
            refusal: watch::Sender::new(None),
            turn: tokio::sync::Mutex::new(()),
        }
    }

    pub(crate) fn full(&self) -> bool {
        self.slots.available_permits() == 0
    }

    pub(crate) async fn enter(
        &self,
        patience: Duration,
        since: &mut Option<Instant>,
        mut refused: impl FnMut(),
    ) -> Result<Pass<'_>, String> {
        loop {
            let Some(refusal) = self.current() else {
                let slot = self.slot().await?;
                if self.current().is_none() {
                    return Ok(Pass {
                        _slot: slot,
                        _turn: None,
                    });
                }
                continue;
            };
            refused();
            let deadline = *since.get_or_insert_with(Instant::now) + patience;
            if refusal.until > deadline {
                return Err(refusal.too_long());
            }
            let mut opened = self.refusal.subscribe();
            let turn = tokio::select! {
                turn = timeout_at(deadline, self.turn.lock()) => {
                    turn.map_err(|_| refusal.reason)?
                }
                _ = opened.wait_for(Option::is_none) => continue,
            };
            while let Some(refusal) = self.current() {
                if refusal.until > deadline {
                    return Err(refusal.too_long());
                }
                if refusal.until <= Instant::now() {
                    return Ok(Pass {
                        _slot: self.slot().await?,
                        _turn: Some(turn),
                    });
                }
                sleep_until(refusal.until).await;
            }
        }
    }

    pub(crate) fn refuse(&self, reason: &str, retry_after: Option<Duration>) {
        let now = Instant::now();
        self.refusal.send_modify(|refusal| {
            let (count, until) = match refusal.as_ref() {
                Some(earlier) if earlier.until > now => (earlier.count, earlier.until),
                Some(earlier) => ((earlier.count + 1).min(DOUBLINGS), now),
                None => (1, now),
            };
            *refusal = Some(Refusal {
                until: until.max(now + pause(count, retry_after)),
                count,
                reason: reason.to_owned(),
            });
        });
    }

    pub(crate) fn open(&self) {
        self.refusal
            .send_if_modified(|refusal| refusal.take().is_some());
    }

    fn current(&self) -> Option<Refusal> {
        self.refusal.borrow().clone()
    }

    async fn slot(&self) -> Result<SemaphorePermit<'_>, String> {
        self.slots
            .acquire()
            .await
            .map_err(|_| "model queue closed".to_owned())
    }
}

pub(crate) fn pause(count: u32, retry_after: Option<Duration>) -> Duration {
    let grown = (Duration::from_millis(250) * 2_u32.saturating_pow(count)).min(LONGEST);
    let wait = grown.max(retry_after.unwrap_or_default());
    let noise = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.subsec_micros() % 256);
    wait.saturating_add(wait.min(LONGEST) * noise / 1024)
}

#[cfg(test)]
mod tests;
