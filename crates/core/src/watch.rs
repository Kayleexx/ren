use crate::{
    agent::{Inner, lock},
    clock::{Clock, SystemClock},
    id::{IdSource, SystemIds},
    resource::Pressure,
    storage::{Kept, Redo, StorageError},
    tool::Sandbox,
};
use protocol::{RequestId, RunId, WorkspaceId};
use rustix::{
    fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags},
    io::Errno,
};
use std::{
    collections::{HashMap, HashSet},
    mem::MaybeUninit,
    os::fd::OwnedFd,
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::{
    sync::mpsc,
    time::{Instant, sleep_until},
};

const MOST_FOLDERS: usize = 4096;
const QUIET: Duration = Duration::from_secs(1);
const LONGEST: Duration = Duration::from_secs(5);
const BUSY_PAUSE: Duration = Duration::from_secs(2);
const PATIENCE: Duration = Duration::from_secs(30);

struct Folder {
    watch: i32,
    runs: HashSet<RunId>,
}

#[derive(Default)]
struct Watches {
    notify: Option<OwnedFd>,
    events: Option<mpsc::Receiver<(i32, ReadFlags)>>,
    runs: HashMap<RunId, (WorkspaceId, Vec<PathBuf>)>,
    folders: HashMap<PathBuf, Folder>,
    paths: HashMap<i32, PathBuf>,
    pages: HashMap<RunId, (Instant, Duration)>,
    redos: HashMap<RunId, Instant>,
}

fn listen() -> std::io::Result<(OwnedFd, mpsc::Receiver<(i32, ReadFlags)>)> {
    let notify = inotify::init(CreateFlags::CLOEXEC)?;
    let reading = notify.try_clone()?;
    let (sender, events) = mpsc::channel(256);
    thread::Builder::new()
        .name("file-watch".into())
        .spawn(move || {
            let mut buffer = [MaybeUninit::uninit(); 4096];
            let mut reader = inotify::Reader::new(&reading, &mut buffer);
            loop {
                match reader.next() {
                    Ok(event) => {
                        if sender.blocking_send((event.wd(), event.events())).is_err() {
                            return;
                        }
                    }
                    Err(Errno::INTR) => {}
                    Err(error) => {
                        tracing::warn!(%error, "could not read file events");
                        return;
                    }
                }
            }
        })?;
    Ok((notify, events))
}

impl Drop for Watches {
    fn drop(&mut self) {
        self.events = None;
        if let Some(notify) = &self.notify
            && let Ok(watch) = inotify::add_watch(notify, "/", WatchFlags::ATTRIB)
        {
            let _ = inotify::remove_watch(notify, watch);
        }
    }
}

impl Watches {
    fn new() -> Self {
        let mut watches = Self::default();
        match listen() {
            Ok((notify, events)) => {
                watches.notify = Some(notify);
                watches.events = Some(events);
            }
            Err(error) => {
                tracing::warn!(%error, "cannot watch files; kept results are checked on request");
            }
        }
        watches
    }

    fn set(&mut self, run: RunId, workspace: WorkspaceId, wanted: Vec<PathBuf>) -> bool {
        let Some(notify) = &self.notify else {
            self.runs.insert(run, (workspace, Vec::new()));
            return false;
        };
        let mask = WatchFlags::CREATE
            | WatchFlags::DELETE
            | WatchFlags::MODIFY
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVED_FROM
            | WatchFlags::MOVED_TO
            | WatchFlags::ATTRIB
            | WatchFlags::DELETE_SELF
            | WatchFlags::MOVE_SELF
            | WatchFlags::DONT_FOLLOW
            | WatchFlags::ONLYDIR;
        let mut complete = true;
        let mut held = Vec::new();
        for path in wanted {
            if !self.folders.contains_key(&path) {
                if self.folders.len() >= MOST_FOLDERS {
                    complete = false;
                    continue;
                }
                if remote(&path) {
                    complete = false;
                    continue;
                }
                let Ok(watch) = inotify::add_watch(notify, &path, mask) else {
                    complete = false;
                    continue;
                };
                self.paths.insert(watch, path.clone());
                let runs = HashSet::new();
                self.folders.insert(path.clone(), Folder { watch, runs });
            }
            if let Some(folder) = self.folders.get_mut(&path) {
                folder.runs.insert(run);
                held.push(path);
            }
        }
        let old = self.runs.insert(run, (workspace, held));
        if let Some((_, old)) = old {
            self.release(run, old);
        }
        complete
    }

    fn release(&mut self, run: RunId, paths: Vec<PathBuf>) {
        for path in paths {
            if self
                .runs
                .get(&run)
                .is_some_and(|(_, kept)| kept.contains(&path))
            {
                continue;
            }
            let Some(folder) = self.folders.get_mut(&path) else {
                continue;
            };
            folder.runs.remove(&run);
            if folder.runs.is_empty() {
                let watch = folder.watch;
                self.folders.remove(&path);
                self.paths.remove(&watch);
                if let Some(notify) = &self.notify {
                    let _ = inotify::remove_watch(notify, watch);
                }
            }
        }
    }

    fn forget(&mut self, run: RunId) {
        self.pages.remove(&run);
        self.redos.remove(&run);
        if let Some((_, paths)) = self.runs.remove(&run) {
            self.release(run, paths);
        }
    }

    async fn touched(&mut self) -> HashSet<RunId> {
        let mut touched = HashSet::new();
        let Some(events) = &mut self.events else {
            return std::future::pending().await;
        };
        let Some(mut next) = events.recv().await else {
            self.events = None;
            return self.runs.keys().copied().collect();
        };
        loop {
            let (watch, flags) = next;
            if flags.contains(ReadFlags::QUEUE_OVERFLOW) {
                touched.extend(self.runs.keys().copied());
            }
            let folder = self.paths.get(&watch).and_then(|p| self.folders.get(p));
            touched.extend(folder.into_iter().flat_map(|f| f.runs.iter().copied()));
            if flags.contains(ReadFlags::IGNORED)
                && let Some(path) = self.paths.remove(&watch)
            {
                self.folders.remove(&path);
            }
            let Some(events) = &mut self.events else {
                break;
            };
            match events.try_recv() {
                Ok(more) => next = more,
                Err(_) => break,
            }
        }
        touched
    }
}

async fn next_time(at: Option<Instant>) {
    match at {
        Some(at) => sleep_until(at).await,
        None => std::future::pending().await,
    }
}

pub(crate) fn remote(path: &std::path::Path) -> bool {
    const SHARED: [u64; 7] = [
        0x6969,
        0x517B,
        0x564C,
        0xFF53_4D42,
        0xFE53_4D42,
        0x6573_5546,
        0x0102_1997,
    ];
    rustix::fs::statfs(path)
        .is_ok_and(|found| SHARED.contains(&u64::try_from(found.f_type).unwrap_or_default()))
}

fn wanted(sandbox: &Sandbox, kept: &Kept) -> (Vec<PathBuf>, bool) {
    let mut folders = HashSet::new();
    let mut complete = true;
    for read in kept.reads.iter().filter(|read| read.tool != "web_fetch") {
        let arguments: serde_json::Value =
            serde_json::from_str(&read.arguments).unwrap_or_default();
        let path = arguments
            .get("path")
            .and_then(|p| p.as_str())
            .unwrap_or(".");
        let deep = read.tool == "search_files";
        let (found, all) = sandbox.folders(path, deep, MOST_FOLDERS);
        folders.extend(found);
        complete &= all;
    }
    (folders.into_iter().collect(), complete)
}

impl Inner {
    pub(crate) async fn watcher(self: Arc<Self>) {
        let mut changes = self.store.changes();
        let mut watches = Watches::new();
        let mut dirty = HashSet::new();
        let mut since = None;
        let mut due = Instant::now();
        if let Err(error) = self.follow(&mut watches, &mut dirty).await {
            tracing::warn!(%error, "could not watch kept results");
        }
        loop {
            if dirty.is_empty() {
                since = None;
            } else if since.is_none() {
                since = Some(Instant::now());
                due = Instant::now() + QUIET;
            }
            let page = watches.pages.values().map(|(at, _)| *at).min();
            let redo = watches.redos.values().copied().min();
            tokio::select! {
                () = self.shutdown.cancelled() => return,
                changed = changes.changed() => {
                    if changed.is_err() { return }
                    if let Err(error) = self.follow(&mut watches, &mut dirty).await {
                        tracing::warn!(%error, "could not watch kept results");
                    }
                }
                touched = watches.touched() => {
                    if !touched.is_empty() {
                        dirty.extend(touched);
                        let latest = since.unwrap_or_else(Instant::now) + LONGEST;
                        due = (Instant::now() + QUIET).min(latest);
                    }
                }
                () = next_time(redo) => self.redo(&mut watches).await,
                () = next_time(page) => {
                    let now = Instant::now();
                    let longest = self.web.every() * 24;
                    for (run, (at, every)) in &mut watches.pages {
                        if *at <= now {
                            dirty.insert(*run);
                            *every = (*every * 2).min(longest);
                            *at = now + *every;
                        }
                    }
                }
                () = sleep_until(due), if !dirty.is_empty() => {
                    if self.busy(since).await {
                        due = Instant::now() + BUSY_PAUSE;
                        continue;
                    }
                    for run in std::mem::take(&mut dirty) {
                        if self.shutdown.is_cancelled() {
                            return;
                        }
                        if let Err(error) = self.look(&mut watches, run).await {
                            tracing::warn!(%error, %run, "could not check a kept result");
                        }
                    }
                }
            }
        }
    }

    async fn busy(&self, since: Option<Instant>) -> bool {
        if self.governor.pressure() == Pressure::Critical {
            return true;
        }
        since.is_some_and(|since| since.elapsed() < PATIENCE)
            && self
                .store
                .call(|db| db.has_foreground())
                .await
                .unwrap_or(false)
    }

    async fn follow(
        &self,
        watches: &mut Watches,
        dirty: &mut HashSet<RunId>,
    ) -> Result<(), StorageError> {
        let kept: HashMap<RunId, WorkspaceId> = self
            .store
            .call(|db| db.kept_runs())
            .await?
            .into_iter()
            .map(|(workspace, run)| (run, workspace))
            .collect();
        let dropped: Vec<RunId> = watches
            .runs
            .keys()
            .filter(|run| !kept.contains_key(run))
            .copied()
            .collect();
        for run in dropped {
            watches.forget(run);
            dirty.remove(&run);
            lock(&self.unwatched).remove(&run);
        }
        let due = self.store.call(|db| db.redo_due()).await?;
        watches.redos.retain(|run, _| due.contains(run));
        let quiet = self.web.every() / 60;
        for run in due {
            watches
                .redos
                .entry(run)
                .or_insert_with(|| Instant::now() + quiet);
        }
        for (run, workspace) in kept {
            watches.runs.entry(run).or_insert_with(|| {
                dirty.insert(run);
                (workspace, Vec::new())
            });
        }
        Ok(())
    }

    async fn redo(self: &Arc<Self>, watches: &mut Watches) {
        let now = Instant::now();
        let ready: Vec<RunId> = watches
            .redos
            .iter()
            .filter(|(_, at)| **at <= now)
            .map(|(run, _)| *run)
            .collect();
        for run in ready {
            watches.redos.remove(&run);
            let request = RequestId::new(SystemIds.next_uuid());
            match self.store.call(move |db| db.redo(run, request)).await {
                Ok(Redo::Started(agent)) => self.asked(agent),
                Ok(Redo::Waiting(at)) => {
                    let wait = at.0.saturating_sub(SystemClock.now().0);
                    let wait = Duration::from_millis(u64::try_from(wait).unwrap_or_default());
                    watches.redos.insert(run, Instant::now() + wait);
                }
                Ok(Redo::Blocked | Redo::Nothing) => {}
                Err(error) => tracing::warn!(%error, %run, "could not redo a result"),
            }
        }
    }

    async fn look(self: &Arc<Self>, watches: &mut Watches, run: RunId) -> Result<(), String> {
        let Some(workspace) = watches.runs.get(&run).map(|(workspace, _)| *workspace) else {
            return Ok(());
        };
        let kept = self
            .store
            .call(move |db| db.kept(workspace, Some(run)))
            .await
            .map_err(|e| e.to_string())?;
        let Some(kept) = kept.into_iter().next() else {
            return Ok(());
        };
        let sandbox = self.sandbox(workspace).await.map_err(|e| e.message)?;
        let sandbox = self
            .sandbox_for(&sandbox, run)
            .await
            .map_err(|e| e.message)?;
        let paged = crate::kept::pages(&kept).next().is_some();
        if paged {
            let every = self.web.every();
            watches
                .pages
                .entry(run)
                .or_insert_with(|| (Instant::now() + every, every));
        }
        let (folders, listed) = tokio::task::spawn_blocking(move || wanted(&sandbox, &kept))
            .await
            .map_err(|e| e.to_string())?;
        let complete = watches.set(run, workspace, folders) && listed;
        if complete {
            lock(&self.unwatched).remove(&run);
        } else {
            lock(&self.unwatched).insert(run);
        }
        let max_age = self.web.every() / 2;
        if paged {
            let inner = Arc::clone(self);
            self.tasks.spawn(async move {
                if let Err(error) = inner.check(workspace, Some(run), max_age).await {
                    tracing::warn!(error = %error.message, %run, "could not check a kept result");
                }
            });
            return Ok(());
        }
        self.check(workspace, Some(run), max_age)
            .await
            .map_err(|e| e.message)?;
        Ok(())
    }
}
