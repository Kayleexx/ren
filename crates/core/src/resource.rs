//! Admission of local work under changing resource pressure.
//!
//! Nothing here runs in the background: the system is read only when work asks to start, and a
//! reading is reused for a second. Inference servers are separate processes that Ren never
//! unloads or reconfigures; their memory use simply shows up as less available memory.

use std::{
    fs,
    path::Path,
    pin::pin,
    sync::{
        Arc, Mutex, PoisonError, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore, SemaphorePermit},
    time::{Instant, sleep, timeout},
};

const MIB: u64 = 1024 * 1024;
/// Below this not even a single run is started.
const FLOOR: u64 = 128 * MIB;
const SMALLEST_FLOOR: u64 = 16 * MIB;
/// Counted for every admitted run, whose buffers may not be allocated yet.
const RUN_RESERVE: u64 = 64 * MIB;
const MIN_DISK: u64 = 100 * MIB;
const MAX_RUNS: usize = 4;
const MAX_TOOLS: usize = 4;
const SAMPLE_TTL: Duration = Duration::from_secs(1);
/// Pressure must stay lower this long before limits are raised again.
const COOLDOWN: Duration = Duration::from_secs(15);
const RECHECK: Duration = Duration::from_secs(2);

/// What the system reports now. `None` means unknown, never unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Sample {
    /// Respects CPU affinity and container quotas.
    pub cpus: usize,
    /// Respects container memory limits.
    pub memory_total: Option<u64>,
    pub memory_available: Option<u64>,
    /// Share of the last 10 s in which some, or all, tasks stalled on memory.
    pub stall_some: Option<f32>,
    pub stall_full: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gpu {
    pub vendor: &'static str,
    /// Unknown unless the driver publishes it; no GPU is ever initialized to find out.
    pub vram_total: Option<u64>,
    pub vram_used: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Pressure {
    Normal,
    Constrained,
    Critical,
}

fn floor(total: u64) -> u64 {
    (total / 4).clamp(SMALLEST_FLOOR, FLOOR)
}

impl Pressure {
    fn of(sample: &Sample, available: Option<u64>) -> Self {
        let (Some(total), Some(available)) = (sample.memory_total, available) else {
            return Self::Constrained;
        };
        let stalled = |value: Option<f32>, limit| value.is_some_and(|v| v > limit);
        if available < (total / 20).max(floor(total) / 2) || stalled(sample.stall_full, 10.0) {
            Self::Critical
        } else if available < (total / 100 * 15).max(floor(total))
            || stalled(sample.stall_some, 20.0)
        {
            Self::Constrained
        } else {
            Self::Normal
        }
    }
}

/// Reads CPU and memory, applying the limits of every enclosing cgroup.
pub fn sample() -> Sample {
    let read = |path: &Path| fs::read_to_string(path).unwrap_or_default();
    let meminfo = read(Path::new("/proc/meminfo"));
    let kib = |name: &str| field(&meminfo, name).map(|v| v * 1024);
    let mut total = kib("MemTotal:");
    let mut available = kib("MemAvailable:");

    let membership = read(Path::new("/proc/self/cgroup"));
    if let Some(path) = membership.lines().find_map(|l| l.strip_prefix("0::/")) {
        let mount = Path::new("/sys/fs/cgroup");
        for group in mount.join(path).ancestors() {
            let number = |file: &str| read(&group.join(file)).trim().parse::<u64>().ok();
            // "max" does not parse: no limit at this level.
            if let (Some(limit), Some(used)) = (number("memory.max"), number("memory.current")) {
                let cache = field(&read(&group.join("memory.stat")), "inactive_file ");
                let free = limit.saturating_sub(used.saturating_sub(cache.unwrap_or(0)));
                total = Some(total.map_or(limit, |t| t.min(limit)));
                available = Some(available.map_or(free, |a| a.min(free)));
            }
            if group == mount {
                break;
            }
        }
    }

    let psi = read(Path::new("/proc/pressure/memory"));
    let stall = |kind: &str| {
        let line = psi.lines().find(|l| l.starts_with(kind))?;
        let value = line
            .split_whitespace()
            .find_map(|w| w.strip_prefix("avg10="));
        value?.parse().ok()
    };
    Sample {
        cpus: std::thread::available_parallelism().map_or(1, usize::from),
        memory_total: total,
        memory_available: available,
        stall_some: stall("some"),
        stall_full: stall("full"),
    }
}

fn field(text: &str, name: &str) -> Option<u64> {
    let line = text.lines().find_map(|l| l.strip_prefix(name))?;
    line.split_whitespace().next()?.parse().ok()
}

pub fn gpus() -> Vec<Gpu> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut gpus = Vec::new();
    for entry in entries.flatten() {
        // `card0` is a device; `card0-HDMI-A-1` is one of its connectors.
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_prefix("card")
            .is_some_and(|n| n.parse::<u32>().is_ok())
        {
            continue;
        }
        let device = entry.path().join("device");
        let read = |file: &str| fs::read_to_string(device.join(file)).ok();
        let number = |file: &str| read(file)?.trim().parse().ok();
        gpus.push(Gpu {
            vendor: match read("vendor").as_deref().map(str::trim) {
                Some("0x10de") => "NVIDIA",
                Some("0x1002") => "AMD",
                Some("0x8086") => "Intel",
                _ => "unknown",
            },
            vram_total: number("mem_info_vram_total"),
            vram_used: number("mem_info_vram_used"),
        });
    }
    gpus
}

/// Free space for unprivileged writers on the filesystem holding `path`.
pub fn disk_available(path: &Path) -> Option<u64> {
    let stat = rustix::fs::statvfs(path).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

pub const TESTED_SYSTEMS: [&str; 2] = ["ext4", "btrfs"];

pub fn file_system(path: &Path) -> Option<String> {
    let real = path.ancestors().find_map(|near| near.canonicalize().ok())?;
    let mounts = std::fs::read_to_string("/proc/self/mountinfo").ok()?;
    system_at(&mounts, &real)
}

fn system_at(mounts: &str, path: &Path) -> Option<String> {
    mounts
        .lines()
        .filter_map(|line| {
            let (place, about) = line.split_once(" - ")?;
            let folder = place.split(' ').nth(4)?;
            let folder = [
                ("\\040", " "),
                ("\\011", "\t"),
                ("\\012", "\n"),
                ("\\134", "\\"),
            ]
            .iter()
            .fold(folder.to_owned(), |name, (code, c)| name.replace(code, c));
            let depth = Path::new(&folder).components().count();
            path.starts_with(&folder).then(|| {
                (
                    depth,
                    about.split(' ').next().unwrap_or_default().to_owned(),
                )
            })
        })
        .max_by_key(|(depth, _)| *depth)
        .map(|(_, system)| system)
}

pub(crate) fn disk_is_low(path: &Path) -> bool {
    disk_available(path).is_some_and(|free| free < MIN_DISK)
}

struct State {
    reading: Option<(Instant, Sample)>,
    pressure: Pressure,
    /// Since when every reading has called for less pressure.
    calm_since: Option<Instant>,
    active: usize,
}

pub(crate) struct Governor {
    probe: Box<dyn Fn() -> Sample + Send + Sync>,
    state: Mutex<State>,
    freed: Notify,
    /// A fair queue: whoever has waited longest is admitted next.
    turn: tokio::sync::Mutex<()>,
    tools: Arc<Semaphore>,
    width: usize,
    busy: Mutex<Vec<Weak<Instant>>>,
    /// Taken in addition while under pressure, serializing that kind of work.
    tight_tools: Arc<Semaphore>,
    tight_inference: Semaphore,
}

impl std::fmt::Debug for Governor {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Governor").finish_non_exhaustive()
    }
}

/// An admitted run; dropping it frees the place.
#[derive(Debug)]
pub(crate) struct Admission<'a> {
    governor: &'a Governor,
    held: AtomicBool,
}

impl Admission<'_> {
    pub(crate) fn release(&self) {
        if self.held.swap(false, Ordering::SeqCst) {
            self.governor.with_state(|state| state.active -= 1);
            self.governor.freed.notify_waiters();
        }
    }

    pub(crate) async fn rest(&self, pause: Duration) {
        self.release();
        sleep(pause).await;
        self.regain().await;
    }

    pub(crate) async fn regain(&self) {
        if !self.held.load(Ordering::SeqCst) {
            let again = self.governor.readmit().await;
            again.held.store(false, Ordering::SeqCst);
            self.held.store(true, Ordering::SeqCst);
        }
    }
}

impl Drop for Admission<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

const STUCK: &str = "every tool slot is held by an unresponsive operation";

struct Held {
    _deadline: Arc<Instant>,
    _permit: ToolPermit,
}

#[derive(Debug)]
pub(crate) struct ToolPermit {
    _slot: Option<OwnedSemaphorePermit>,
    _tight: Option<OwnedSemaphorePermit>,
}

impl Governor {
    pub(crate) fn new(probe: impl Fn() -> Sample + Send + Sync + 'static) -> Self {
        let cpus = probe().cpus;
        let width = (cpus / 2).clamp(1, MAX_TOOLS);
        Self {
            probe: Box::new(probe),
            state: Mutex::new(State {
                reading: None,
                pressure: Pressure::Normal,
                calm_since: None,
                active: 0,
            }),
            freed: Notify::new(),
            turn: tokio::sync::Mutex::new(()),
            tools: Arc::new(Semaphore::new(width)),
            width,
            busy: Mutex::default(),
            tight_tools: Arc::new(Semaphore::new(1)),
            tight_inference: Semaphore::new(1),
        }
    }

    fn with_state<T>(&self, action: impl FnOnce(&mut State) -> T) -> T {
        action(&mut self.state.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The current reading and pressure. Pressure rises at once and falls only after readings
    /// have stayed below the threshold, with a margin, for the whole cooldown.
    fn observe(&self, state: &mut State) -> (Sample, Pressure) {
        let now = Instant::now();
        if let Some((at, sample)) = state.reading
            && now - at < SAMPLE_TTL
        {
            return (sample, state.pressure);
        }
        let sample = (self.probe)();
        let raw = Pressure::of(&sample, sample.memory_available);
        let calm = Pressure::of(&sample, sample.memory_available.map(|a| a / 3 * 2));
        let first = state.reading.is_none();
        if first || raw > state.pressure {
            (state.pressure, state.calm_since) = (raw, None);
        } else if calm >= state.pressure {
            state.calm_since = None;
        } else if now - *state.calm_since.get_or_insert(now) >= COOLDOWN {
            (state.pressure, state.calm_since) = (calm, None);
        }
        state.reading = Some((now, sample));
        (sample, state.pressure)
    }

    pub(crate) fn pressure(&self) -> Pressure {
        self.with_state(|state| self.observe(state).1)
    }

    /// Admits one more run, or says why not. One run is always allowed above the floor, so a
    /// model server filling memory can slow Ren but never stall it.
    fn try_admit(&self) -> Result<(), &'static str> {
        const MEMORY: &str = "waiting for available memory";
        const SLOT: &str = "waiting for an available slot";
        self.with_state(|state| {
            let (sample, pressure) = self.observe(state);
            let active = state.active;
            let limit = match pressure {
                Pressure::Normal => sample.cpus.clamp(1, MAX_RUNS),
                Pressure::Constrained => sample.cpus.clamp(1, 2),
                Pressure::Critical => 1,
            };
            if active >= limit {
                return Err(if pressure == Pressure::Normal {
                    SLOT
                } else {
                    MEMORY
                });
            }
            match (sample.memory_available, sample.memory_total) {
                (Some(available), Some(total)) => {
                    let headroom = (total / 10).clamp(256 * MIB, 2048 * MIB);
                    let needed = match active {
                        0 => floor(total),
                        n => headroom + (n as u64 + 1) * RUN_RESERVE,
                    };
                    if available < needed {
                        return Err(MEMORY);
                    }
                }
                _ if active > 0 => return Err(SLOT),
                _ => {}
            }
            state.active += 1;
            Ok(())
        })
    }

    /// Waits for a place. `blocked` hears each new reason for waiting.
    pub(crate) async fn admit(&self, blocked: impl FnMut(&'static str)) -> Admission<'_> {
        let _turn = self.turn.lock().await;
        self.place(blocked).await
    }

    async fn readmit(&self) -> Admission<'_> {
        self.place(|_| {}).await
    }

    async fn place(&self, mut blocked: impl FnMut(&'static str)) -> Admission<'_> {
        let mut told = None;
        loop {
            let freed = self.freed.notified();
            tokio::pin!(freed);
            // Registered before checking, so a release in between is not lost.
            freed.as_mut().enable();
            let Err(reason) = self.try_admit() else {
                return Admission {
                    governor: self,
                    held: AtomicBool::new(true),
                };
            };
            if told != Some(reason) {
                told = Some(reason);
                blocked(reason);
            }
            // Memory can recover without any run finishing; only a waiter polls for that.
            tokio::select! {
                () = freed => {}
                () = sleep(RECHECK) => {}
            }
        }
    }

    pub(crate) async fn tool(&self) -> ToolPermit {
        let tight = match self.pressure() {
            Pressure::Normal => None,
            // Acquiring fails only on a closed semaphore, which never happens here.
            _ => Arc::clone(&self.tight_tools).acquire_owned().await.ok(),
        };
        ToolPermit {
            _slot: Arc::clone(&self.tools).acquire_owned().await.ok(),
            _tight: tight,
        }
    }

    pub(crate) fn tool_width(&self) -> usize {
        self.width
    }

    pub(crate) async fn run_tool<T: Send + 'static>(
        &self,
        limit: Duration,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T, String> {
        let mut waiting = pin!(self.tool());
        let permit = loop {
            if let Ok(permit) = timeout(limit, &mut waiting).await {
                break permit;
            }
            let usable = match self.pressure() {
                Pressure::Normal => self.width,
                _ => 1,
            };
            if self.overdue() >= usable {
                return Err(STUCK.to_owned());
            }
        };
        let deadline = Arc::new(Instant::now() + limit);
        {
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            busy.retain(|running| running.strong_count() > 0);
            busy.push(Arc::downgrade(&deadline));
        }
        let held = Held {
            _deadline: deadline,
            _permit: permit,
        };
        let work = tokio::task::spawn_blocking(move || {
            let _held = held;
            work()
        });
        match timeout(limit, work).await {
            Ok(Ok(done)) => Ok(done),
            Ok(Err(error)) => Err(format!("tool crashed: {error}")),
            Err(_) => Err("tool timed out".to_owned()),
        }
    }

    fn overdue(&self) -> usize {
        let now = Instant::now();
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(Weak::upgrade)
            .filter(|deadline| now >= **deadline)
            .count()
    }

    /// Serializes inference on this machine while it is under pressure.
    pub(crate) async fn local_inference(&self) -> Option<SemaphorePermit<'_>> {
        match self.pressure() {
            Pressure::Normal => None,
            _ => self.tight_inference.acquire().await.ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use tokio::time::{advance, timeout};

    const GIB: u64 = 1024 * MIB;

    #[test]
    fn the_disk_type_comes_from_the_nearest_mount() {
        let mounts = "21 1 0:20 / / rw - ext4 /dev/a rw\n\
                      22 21 0:21 / /home/my\\040work rw shared:1 - xfs /dev/b rw\n\
                      23 21 0:22 / /home/my\\040work rw - btrfs /dev/c rw\n";
        let at = |path| system_at(mounts, Path::new(path));
        assert_eq!(at("/home/other").as_deref(), Some("ext4"));
        assert_eq!(at("/home/my work/ren").as_deref(), Some("btrfs"));
        assert_eq!(at("/home/my worker").as_deref(), Some("ext4"));
        assert_eq!(system_at("", Path::new("/")), None);
    }

    /// A governor whose readings the test controls. `None` is unknown memory.
    fn governor(cpus: usize, total: u64) -> (Arc<Governor>, Arc<Mutex<Option<u64>>>) {
        let available = Arc::new(Mutex::new(Some(total / 2)));
        let reading = Arc::clone(&available);
        let governor = Governor::new(move || {
            let available = *reading.lock().unwrap_or_else(PoisonError::into_inner);
            Sample {
                cpus,
                memory_total: available.map(|_| total),
                memory_available: available,
                ..Sample::default()
            }
        });
        (Arc::new(governor), available)
    }

    fn set(available: &Mutex<Option<u64>>, value: Option<u64>) {
        *available.lock().unwrap_or_else(PoisonError::into_inner) = value;
    }

    fn admitted(governor: &Governor) -> usize {
        std::iter::from_fn(|| governor.try_admit().ok())
            .take(10)
            .count()
    }

    #[tokio::test(start_paused = true)]
    async fn limits_follow_cpus_memory_and_unknowns() {
        assert_eq!(admitted(&governor(16, 32 * GIB).0), MAX_RUNS);
        assert_eq!(admitted(&governor(1, 32 * GIB).0), 1);
        // A 1 GiB container: headroom and reservations still allow a few runs.
        assert_eq!(admitted(&governor(2, GIB).0), 2);

        let (unknown, available) = governor(8, 8 * GIB);
        set(&available, None);
        assert_eq!(admitted(&unknown), 1);

        // Nearly full: one run for progress; below the floor, none.
        for (free, expected) in [(200 * MIB, 1), (64 * MIB, 0)] {
            let (low, available) = governor(8, 8 * GIB);
            set(&available, Some(free));
            assert_eq!(admitted(&low), expected, "{free}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn small_limits_run_one_task_at_a_time_instead_of_none_forever() {
        for total in [48 * MIB, 64 * MIB, 128 * MIB, 256 * MIB] {
            let free = total - 22 * MIB;
            let small = Governor::new(move || Sample {
                cpus: 4,
                memory_total: Some(total),
                memory_available: Some(free),
                ..Sample::default()
            });
            assert_eq!(admitted(&small), 1, "{total}");
            assert_eq!(small.pressure(), Pressure::Normal, "{total}");
        }
        let full = Governor::new(|| Sample {
            cpus: 4,
            memory_total: Some(128 * MIB),
            memory_available: Some(20 * MIB),
            ..Sample::default()
        });
        assert_eq!(admitted(&full), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn pressure_rises_at_once_and_falls_with_margin_and_cooldown() {
        let (governor, available) = governor(8, 16 * GIB);
        assert_eq!(governor.pressure(), Pressure::Normal);
        set(&available, Some(GIB));
        advance(SAMPLE_TTL).await;
        assert_eq!(governor.pressure(), Pressure::Constrained);

        // Just above the threshold is not enough, however long it lasts.
        set(&available, Some(GIB * 5 / 2));
        advance(COOLDOWN * 2).await;
        assert_eq!(governor.pressure(), Pressure::Constrained);
        set(&available, Some(8 * GIB));
        advance(SAMPLE_TTL).await;
        assert_eq!(governor.pressure(), Pressure::Constrained);
        advance(COOLDOWN).await;
        assert_eq!(governor.pressure(), Pressure::Normal);

        set(&available, Some(100 * MIB));
        advance(SAMPLE_TTL).await;
        assert_eq!(governor.pressure(), Pressure::Critical);
        // Recovery right after a rise waits out the cooldown.
        set(&available, Some(8 * GIB));
        advance(SAMPLE_TTL).await;
        assert_eq!(governor.pressure(), Pressure::Critical);
        advance(COOLDOWN).await;
        assert_eq!(governor.pressure(), Pressure::Normal);
    }

    #[tokio::test]
    async fn a_timed_out_tool_keeps_its_permit_until_it_ends() {
        let governor = governor(2, 32 * GIB).0;
        let (finish, blocked) = std::sync::mpsc::channel::<()>();
        let outcome = governor
            .run_tool(Duration::from_millis(10), move || blocked.recv().ok())
            .await;
        assert_eq!(outcome, Err("tool timed out".to_owned()));
        assert_eq!(governor.tools.available_permits(), 0);
        drop(finish);
        drop(governor.tool().await);
        assert_eq!(governor.tools.available_permits(), 1);
    }

    #[tokio::test]
    async fn stuck_tools_fail_later_calls_instead_of_queueing_them() {
        let governor = governor(2, 32 * GIB).0;
        let limit = Duration::from_millis(10);
        let (finish, blocked) = std::sync::mpsc::channel::<()>();
        let hung = governor.run_tool(limit, move || blocked.recv().ok()).await;
        assert_eq!(hung, Err("tool timed out".to_owned()));
        assert_eq!(governor.run_tool(limit, || ()).await, Err(STUCK.to_owned()));
        assert_eq!(governor.tools.available_permits(), 0);
        drop(finish);
        drop(governor.tool().await);
        assert_eq!(governor.run_tool(limit, || ()).await, Ok(()));
        assert_eq!(governor.overdue(), 0);
    }

    #[tokio::test]
    async fn a_hang_abandoned_by_a_cancelled_run_still_counts_as_stuck() {
        let governor = governor(2, 32 * GIB).0;
        let limit = Duration::from_millis(10);
        let (finish, blocked) = std::sync::mpsc::channel::<()>();
        let cancelled = timeout(
            Duration::from_millis(1),
            governor.run_tool(limit, move || blocked.recv().ok()),
        )
        .await;
        assert!(cancelled.is_err());
        assert_eq!(governor.run_tool(limit, || ()).await, Err(STUCK.to_owned()));
        drop(finish);
    }

    #[tokio::test]
    async fn a_busy_slot_that_is_not_stuck_is_waited_for() {
        let governor = governor(2, 32 * GIB).0;
        let held = governor.tool().await;
        let release = async {
            sleep(Duration::from_millis(30)).await;
            drop(held);
        };
        let (done, ()) = tokio::join!(governor.run_tool(Duration::from_millis(10), || ()), release);
        assert_eq!(done, Ok(()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_resting_run_frees_its_place_and_takes_it_back() {
        let governor = governor(1, 32 * GIB).0;
        let first = governor.admit(|_| {}).await;
        let other = async {
            let _second = governor.admit(|_| {}).await;
            governor.with_state(|state| state.active)
        };
        let (active, ()) = tokio::join!(other, first.rest(Duration::from_secs(5)));
        assert_eq!(active, 1);
        assert_eq!(governor.with_state(|state| state.active), 1);
        drop(first);
        assert_eq!(governor.with_state(|state| state.active), 0);
    }

    #[test]
    fn stalling_on_swapped_memory_counts_even_with_memory_free() {
        let with = |some, full| {
            let sample = Sample {
                cpus: 8,
                memory_total: Some(16 * GIB),
                memory_available: Some(8 * GIB),
                stall_some: Some(some),
                stall_full: Some(full),
            };
            Pressure::of(&sample, sample.memory_available)
        };
        assert_eq!(with(0.0, 0.0), Pressure::Normal);
        assert_eq!(with(35.0, 2.0), Pressure::Constrained);
        assert_eq!(with(60.0, 25.0), Pressure::Critical);
    }

    #[test]
    fn a_small_machine_is_judged_by_its_share_free_not_a_fixed_size() {
        let with = |total: u64, available: u64| {
            let sample = Sample {
                cpus: 2,
                memory_total: Some(total),
                memory_available: Some(available),
                ..Sample::default()
            };
            Pressure::of(&sample, sample.memory_available)
        };
        assert_eq!(with(450 * MIB, 400 * MIB), Pressure::Normal);
        assert_eq!(with(450 * MIB, 100 * MIB), Pressure::Constrained);
        assert_eq!(with(450 * MIB, 40 * MIB), Pressure::Critical);
        assert_eq!(with(16 * GIB, 2 * GIB), Pressure::Constrained);
        assert_eq!(with(16 * GIB, 600 * MIB), Pressure::Critical);
    }

    #[tokio::test(start_paused = true)]
    async fn swinging_memory_does_not_make_limits_flap() {
        let (governor, available) = governor(8, 16 * GIB);
        let mut changes = 0;
        let mut last = governor.pressure();
        // Tight for a while, then readings that swing between tight and plenty every few seconds.
        set(&available, Some(GIB));
        for second in 0..180 {
            advance(SAMPLE_TTL).await;
            if second >= 60 {
                let plenty = (second / 3) % 2 == 0;
                set(&available, Some(if plenty { 8 * GIB } else { GIB }));
            }
            let now = governor.pressure();
            changes += u32::from(now != last);
            last = now;
        }
        assert_eq!((changes, last), (1, Pressure::Constrained));
        // Calm that lasts is believed.
        set(&available, Some(8 * GIB));
        for _ in 0..=COOLDOWN.as_secs() {
            advance(SAMPLE_TTL).await;
            last = governor.pressure();
        }
        assert_eq!(last, Pressure::Normal);
    }

    #[tokio::test(start_paused = true)]
    async fn waiters_are_told_why_and_admitted_in_order_when_memory_returns() {
        let (governor, available) = governor(8, 16 * GIB);
        set(&available, Some(10 * MIB));
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut waiters = Vec::new();
        for n in 0..3 {
            let (governor, order) = (Arc::clone(&governor), Arc::clone(&order));
            waiters.push(tokio::spawn(async move {
                let mut reasons = Vec::new();
                let _admission = governor.admit(|reason| reasons.push(reason)).await;
                order.lock().unwrap_or_else(PoisonError::into_inner).push(n);
                reasons
            }));
            tokio::task::yield_now().await;
        }
        advance(RECHECK * 3).await;
        assert!(order.lock().is_ok_and(|o| o.is_empty()));

        set(&available, Some(12 * GIB));
        let mut told = Vec::new();
        for waiter in waiters {
            let finished = timeout(COOLDOWN * 2, waiter).await;
            told.push(finished.ok().and_then(Result::ok).unwrap_or_default());
        }
        assert_eq!(told[0], ["waiting for available memory"]);
        assert!(order.lock().is_ok_and(|o| *o == [0, 1, 2]));
    }

    #[tokio::test(start_paused = true)]
    async fn pressure_serializes_tools_and_local_inference() {
        let (governor, available) = governor(16, 16 * GIB);
        assert!(governor.local_inference().await.is_none());
        let _first = governor.tool().await;
        let _second = governor.tool().await;

        set(&available, Some(GIB));
        advance(SAMPLE_TTL).await;
        let held = governor.local_inference().await;
        assert!(held.is_some());
        let blocked = timeout(SAMPLE_TTL, governor.local_inference()).await;
        assert!(blocked.is_err());
        let _tool = governor.tool().await;
        assert!(timeout(SAMPLE_TTL, governor.tool()).await.is_err());
    }

    /// `cargo test --release -p runtime sampling_cost -- --ignored --nocapture`
    #[test]
    #[ignore = "benchmark"]
    fn sampling_cost() {
        let time = |times: u32, work: &dyn Fn()| {
            let start = std::time::Instant::now();
            for _ in 0..times {
                work();
            }
            start.elapsed() / times
        };
        let governor = Governor::new(sample);
        let _ = governor.pressure();
        println!(
            "cold sample      {:?}",
            time(1000, &|| {
                let _ = sample();
            })
        );
        println!("gpu discovery    {:?}", time(100, &|| drop(gpus())));
        println!(
            "cached decision  {:?}",
            time(100_000, &|| {
                let _ = governor.pressure();
            })
        );
    }
}
