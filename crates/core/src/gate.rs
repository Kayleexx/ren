use crate::secret::Secret;
use protocol::RunId;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::Duration,
};
use tokio::{
    sync::{MutexGuard, Semaphore, SemaphorePermit, watch},
    time::{Instant, sleep_until, timeout_at},
};

const LONGEST: Duration = Duration::from_secs(60);
const DOUBLINGS: u32 = 8;
const FARTHEST: Duration = Duration::from_secs(30 * 24 * 60 * 60);

#[derive(Clone, Debug)]
struct Refusal {
    until: Instant,
    count: u32,
    reason: String,
}

impl Refusal {
    fn too_long(&self) -> String {
        let left = self.until.duration_since(Instant::now()).as_secs();
        format!("{}; it takes no more requests for {left} s", self.reason)
    }
}

#[derive(Debug)]
struct Pool {
    places: Semaphore,
    background: tokio::sync::Mutex<()>,
}

impl Pool {
    fn new(places: usize) -> Self {
        Self {
            places: Semaphore::new(places),
            background: tokio::sync::Mutex::new(()),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ServerGate {
    pub(crate) id: String,
    pool: Arc<Pool>,
    refusal: watch::Sender<Option<Refusal>>,
    turn: tokio::sync::Mutex<()>,
    set_aside: Mutex<HashMap<RunId, Instant>>,
    slow: Mutex<Option<String>>,
}

type Turn<'a> = MutexGuard<'a, ()>;

#[derive(Debug)]
pub(crate) struct Pass<'a> {
    _slot: SemaphorePermit<'a>,
    _turn: Option<Turn<'a>>,
}

const SLOW: u64 = 8;
const MEASURED: u64 = 100;

fn pace(tokens: u64, took: std::time::Duration) -> Option<Option<String>> {
    if tokens < MEASURED || took.is_zero() {
        return None;
    }
    let rate = tokens * 1000 / u64::try_from(took.as_millis()).unwrap_or(u64::MAX).max(1);
    Some((rate < SLOW).then(|| {
        format!(
            "this model writes {rate} tokens a second, so long jobs will be slow; load it fully \
             on the GPU (LM Studio: `lms load <model> --gpu max`)"
        )
    }))
}

#[derive(Debug, Default)]
pub(crate) struct ServerGates {
    pools: Mutex<HashMap<String, Arc<Pool>>>,
    models: Mutex<HashMap<String, Arc<ServerGate>>>,
}

impl ServerGates {
    pub(crate) fn of(
        &self,
        server: &str,
        key: Option<&Secret>,
        model: &str,
        limit: u32,
        shared: bool,
    ) -> (Arc<ServerGate>, bool) {
        let digest = |text: &str| {
            Sha256::digest(text)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        let account = key.map_or_else(String::new, |key| digest(key.expose()));
        let account = format!("{server} {account}");
        let id = digest(&format!("{account} {model}"));
        let place = if shared {
            "this machine".to_owned()
        } else {
            account.clone()
        };
        let pool = Arc::clone(
            crate::agent::lock(&self.pools)
                .entry(place)
                .or_insert_with(|| Arc::new(Pool::new(limit as usize))),
        );
        let mut models = crate::agent::lock(&self.models);
        let fresh = !models.contains_key(&id);
        let gate = models
            .entry(id.clone())
            .or_insert_with(|| Arc::new(ServerGate::new(id, pool)));
        (Arc::clone(gate), fresh)
    }
}

impl ServerGate {
    fn new(id: String, pool: Arc<Pool>) -> Self {
        Self {
            id,
            pool,
            refusal: watch::Sender::new(None),
            turn: tokio::sync::Mutex::new(()),
            set_aside: Mutex::default(),
            slow: Mutex::default(),
        }
    }

    pub(crate) fn set_aside(&self, run: RunId, since: Option<Instant>) {
        if let Some(since) = since {
            crate::agent::lock(&self.set_aside).insert(run, since);
        }
    }

    pub(crate) fn taken_up(&self, run: RunId) -> Option<Instant> {
        crate::agent::lock(&self.set_aside).remove(&run)
    }

    pub(crate) fn next_try(&self) -> Option<Duration> {
        let refusal = self.refusal.borrow();
        let left = |r: &Refusal| r.until.saturating_duration_since(Instant::now());
        refusal.as_ref().map(left)
    }

    pub(crate) fn refusal(&self) -> Option<String> {
        self.refusal.borrow().as_ref().map(|r| r.reason.clone())
    }

    pub(crate) async fn ready(
        &self,
        patience: Duration,
        since: &mut Option<Instant>,
    ) -> Result<Option<Turn<'_>>, String> {
        let mut opened = self.refusal.subscribe();
        loop {
            let Some(refusal) = self.current() else {
                return Ok(None);
            };
            let deadline = *since.get_or_insert_with(Instant::now) + patience;
            if refusal.until > deadline {
                return Err(refusal.too_long());
            }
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
                    return Ok(Some(turn));
                }
                tokio::select! {
                    () = sleep_until(refusal.until) => {}
                    _ = opened.wait_for(Option::is_none) => {}
                }
            }
        }
    }

    pub(crate) fn try_pass(&self) -> Option<Pass<'_>> {
        if self.current().is_some() {
            return None;
        }
        self.pool.places.try_acquire().ok().map(|slot| Pass {
            _slot: slot,
            _turn: None,
        })
    }

    pub(crate) async fn pass<'a>(
        &'a self,
        turn: Option<Turn<'a>>,
        background: bool,
    ) -> Result<Option<Pass<'a>>, String> {
        let _lane = match background {
            true => Some(self.pool.background.lock().await),
            false => None,
        };
        let slot = self
            .pool
            .places
            .acquire()
            .await
            .map_err(|_| "model queue closed".to_owned())?;
        let free = self
            .current()
            .is_none_or(|refusal| turn.is_some() && refusal.until <= Instant::now());
        Ok(free.then_some(Pass {
            _slot: slot,
            _turn: turn,
        }))
    }

    pub(crate) fn refuse(&self, reason: &str, retry_after: Option<Duration>) {
        let now = Instant::now();
        self.refusal.send_modify(|refusal| {
            let (count, until) = match refusal.as_ref() {
                Some(earlier) if earlier.until > now => (earlier.count, earlier.until),
                Some(earlier) if now > earlier.until + LONGEST => (1, now),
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

    pub(crate) fn restore(&self, reason: &str, left: Duration) {
        let until = Instant::now() + left;
        self.refusal.send_if_modified(|refusal| {
            let unknown = refusal.is_none();
            if unknown {
                *refusal = Some(Refusal {
                    until,
                    count: 1,
                    reason: reason.to_owned(),
                });
            }
            unknown
        });
    }

    pub(crate) fn paced(&self, tokens: u64, took: std::time::Duration) {
        if let Some(note) = pace(tokens, took) {
            *self.slow.lock().unwrap_or_else(PoisonError::into_inner) = note;
        }
    }

    pub(crate) fn slow_note(&self) -> Option<String> {
        self.slow
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub(crate) fn open(&self) {
        self.refusal
            .send_if_modified(|refusal| refusal.take().is_some());
    }

    fn current(&self) -> Option<Refusal> {
        self.refusal.borrow().clone()
    }
}

pub(crate) fn pause(count: u32, retry_after: Option<Duration>) -> Duration {
    let grown = (Duration::from_millis(250) * 2_u32.saturating_pow(count)).min(LONGEST);
    let wait = grown.max(
        retry_after
            .filter(|asked| *asked <= FARTHEST)
            .unwrap_or_default(),
    );
    let spread = if wait > grown { LONGEST / 8 } else { LONGEST };
    let noise = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |elapsed| elapsed.subsec_micros() % 256);
    wait.saturating_add(wait.min(spread) * noise / 1024)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod pace_tests {
    use super::pace;
    use std::time::Duration;

    #[test]
    fn a_slow_local_model_is_said_in_one_line_with_the_fix() {
        let note = pace(120, Duration::from_secs(30))
            .flatten()
            .unwrap_or_default();
        assert!(
            note.starts_with("this model writes 4 tokens a second"),
            "{note}"
        );
        assert!(
            note.contains("on the GPU") && !note.contains('\n'),
            "{note}"
        );
        assert_eq!(pace(900, Duration::from_secs(30)), Some(None));
        assert_eq!(pace(10, Duration::from_secs(30)), None);
    }
}
