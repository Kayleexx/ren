mod command;
pub(crate) mod find;
mod hide;
pub(crate) mod mutate;
mod parse;
mod proxy;
pub(crate) mod removal;
mod tamper;
mod verdict;

#[cfg(test)]
mod tests;

use command::lay;
pub(crate) use command::{Commanded, command};
pub(crate) use tamper::{PROBES, breaking, canaries, caught, framework};
pub(crate) use verdict::{
    Changed, Edited, Extra, Old, asked_about, classify, doubted, feedback, flaky, hardened, held,
    plain, retries, test_file, unfinished, untried, verdict,
};

use crate::{
    model::app::Group,
    tool::{GENERATED, holds_secrets},
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    os::unix::fs::{DirBuilderExt, PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Stdio,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};
use tokio::{
    io::AsyncReadExt,
    process::Command,
    sync::OnceCell,
    time::{self, Instant},
};

const PRIVATE: [&str; 4] = [".npmrc", ".netrc", ".pypirc", ".git-credentials"];
const FORWARD: &str = "/tmp/ren-box/rend";
const SOCKET: &str = "/tmp/ren-box/proxy";
const PORT: &str = "3128";
const BWRAP: &str = "/usr/bin/bwrap";
const BASH: &str = "/usr/bin/bash";
const FOLDERS: &str = "checks";
const STARTED: &str = "ren: the sandbox started\n";
const KEPT_OUTPUT: usize = 64 * 1024;
const KEPT_LINE: usize = 4 * 1024;
const MAX_ENTRIES: usize = 100_000;
const MAX_MASKED: usize = 500;
const WATCH: Duration = Duration::from_millis(500);
const GIB: u64 = 1024 * 1024 * 1024;
const NEARLY_FULL: &str = "the disk is nearly full, so it was";

#[derive(Debug)]
pub(crate) struct Scope {
    program: &'static [&'static str],
    works: AtomicBool,
}

static SCOPE: Scope = Scope {
    program: &["/usr/bin/systemd-run"],
    works: AtomicBool::new(false),
};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Limits {
    pub time: Duration,
    pub processes: u32,
    pub file: u64,
    pub spare: u64,
    pub copy: bool,
    pub scope: &'static Scope,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            time: Duration::from_secs(10 * 60),
            processes: 512,
            file: 4 * GIB,
            spare: 2 * GIB,
            copy: false,
            scope: &SCOPE,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Ran {
    pub unrun: Option<String>,
    pub code: Option<i32>,
    pub tests: Option<u32>,
    pub failed: Vec<String>,
    pub disturbed: bool,
    pub output: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<u64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unlimited: bool,
}

impl Ran {
    pub(crate) fn unrun(why: impl Into<String>) -> Self {
        Self {
            unrun: Some(why.into()),
            ..Self::default()
        }
    }

    pub(crate) fn passed(&self) -> bool {
        self.unrun.is_none() && self.code == Some(0)
    }
}

pub(crate) struct Place<'a> {
    pub project: &'a Path,
    pub data_dir: &'a Path,
    pub home: Option<&'a Path>,
    pub overrides: &'a [(String, Option<Vec<u8>>)],
    pub pinned: &'a [String],
}

pub(crate) fn clear(data_dir: &Path) {
    remove(&data_dir.join(FOLDERS));
}

pub(crate) async fn run(command: &str, place: Place<'_>, limits: Limits) -> Ran {
    attempt(command, place, limits)
        .await
        .unwrap_or_else(Ran::unrun)
}

struct Opened {
    project: PathBuf,
    data: PathBuf,
    home: Option<PathBuf>,
}

fn opened(place: &Place<'_>, spare: u64) -> Result<Opened, String> {
    if !Path::new(BWRAP).exists() {
        return Err("bubblewrap is not installed".to_owned());
    }
    let project = place
        .project
        .canonicalize()
        .map_err(|_| "the project folder cannot be opened".to_owned())?;
    let data = place
        .data_dir
        .canonicalize()
        .map_err(|_| "Ren's own folder cannot be opened".to_owned())?;
    if nearly_full(&data, spare) {
        return Err(format!("{NEARLY_FULL} not run"));
    }
    let home = place.home.and_then(|home| home.canonicalize().ok());
    if project.parent().is_none() || home.as_ref().is_some_and(|h| h.starts_with(&project)) {
        return Err("the project is your whole home folder or more".to_owned());
    }
    if data.starts_with(&project) || project.starts_with(&data) {
        return Err("Ren's own folder is inside the project".to_owned());
    }
    Ok(Opened {
        project,
        data,
        home,
    })
}

async fn attempt(command: &str, place: Place<'_>, limits: Limits) -> Result<Ran, String> {
    let Opened {
        project,
        data,
        home,
    } = opened(&place, limits.spare)?;
    let scratch = Scratch::new(&data)?;
    let before = survey(&project).await?;
    let inside = |path: &str| {
        Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
    };
    if !place.overrides.iter().all(|(path, _)| inside(path)) {
        return Err("a file to check lies outside the project".to_owned());
    }
    let unset = |_| "a file could not be set up".to_owned();
    let under = scratch.0.join("draft");
    let mut replaced = Vec::new();
    let shown = if limits.copy || !overlays().await {
        let shown = scratch.0.join("copy");
        tokio::select! {
            copied = duplicate(&project, &shown, limits.time) => copied?,
            () = filled(&scratch.0, limits.spare) => return Err(format!("{NEARLY_FULL} not run")),
        }
        rewrite(&shown, place.overrides).map_err(unset)?;
        Some(shown)
    } else {
        lay(&under, &project, place.overrides).map_err(unset)?;
        replaced.extend(
            place
                .overrides
                .iter()
                .filter(|(path, content)| content.is_some() && place.pinned.contains(path))
                .map(|(path, _)| (under.join(path), project.join(path))),
        );
        None
    };
    let boxed = Boxed {
        project: &project,
        copy: shown.as_deref(),
        under: shown.is_none().then_some(under.as_path()),
        downloads: None,
        scratch: &scratch,
        home: home.as_deref(),
        secrets: &before.secrets,
        replaced: &replaced,
    };
    let mut ran = launch(command, &boxed, limits).await?;
    let written = boxed
        .copy
        .map_or_else(|| scratch.0.join("upper"), Path::to_path_buf);
    ran.disturbed = survey(&project).await?.mark != before.mark
        || rewritten(&written, place.overrides, place.pinned);
    ran.mark = Some(before.mark);
    Ok(ran)
}

fn rewritten(written: &Path, overrides: &[(String, Option<Vec<u8>>)], pinned: &[String]) -> bool {
    overrides
        .iter()
        .filter(|(path, _)| crate::receipt::coded(path) && !pinned.contains(path))
        .any(|(path, content)| {
            let at = written.join(path);
            let Ok(found) = fs::symlink_metadata(&at) else {
                return false;
            };
            match content {
                Some(content) => !found.is_file() || fs::read(at).is_ok_and(|now| now != *content),
                None => found.is_file(),
            }
        })
}

fn rewrite(copy: &Path, overrides: &[(String, Option<Vec<u8>>)]) -> std::io::Result<()> {
    for (path, _) in overrides.iter().filter(|(_, content)| content.is_none()) {
        match fs::remove_file(copy.join(path)) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    for (path, content) in overrides {
        let Some(content) = content else { continue };
        let at = copy.join(path);
        if at.is_dir() {
            emptied(&at)?;
        }
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&at, content)?;
    }
    Ok(())
}

fn emptied(folder: &Path) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            emptied(&entry.path())?;
        }
    }
    fs::remove_dir(folder)
}

async fn launch(command: &str, boxed: &Boxed<'_>, limits: Limits) -> Result<Ran, String> {
    let script = format!(
        "ulimit -u {} -c 0 -f {} || exit 125\nprintf '{}'\nexec /bin/sh -c \"$1\" 2>&1",
        limits.processes,
        limits.file / 1024,
        STARTED.replace('\n', "\\n"),
    );
    let mut inner: Vec<OsString> = vec![BWRAP.into()];
    inner.extend(sandbox(boxed));
    inner.push("--".into());
    if boxed.downloads.is_some() {
        inner.extend([FORWARD, "box-forward", SOCKET, PORT].map(OsString::from));
    }
    inner.extend([BASH, "-c", &script, "bash", command].map(OsString::from));
    let mut retried = false;
    loop {
        let mut arguments = limiter(limits.scope).await;
        let limited = !arguments.is_empty();
        arguments.extend_from_slice(&inner);
        match drive(arguments, &boxed.scratch.0, limits).await? {
            Drove::Ran(mut ran) => {
                ran.unlimited = !limited;
                return Ok(ran);
            }
            Drove::Unstarted(_) if limited && !retried => {
                limits.scope.works.store(false, Ordering::Relaxed);
                retried = true;
            }
            Drove::Unstarted(why) => return Err(why),
        }
    }
}

pub(crate) async fn overlays() -> bool {
    static FOUND: OnceCell<bool> = OnceCell::const_new();
    *FOUND
        .get_or_init(|| async {
            let said = Command::new(BWRAP).arg("--version").output().await;
            said.is_ok_and(|said| {
                let text = String::from_utf8_lossy(&said.stdout);
                let version = text.split_whitespace().nth(1).unwrap_or_default();
                let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
                let found: (u32, u32) = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));
                found >= (0, 11)
            })
        })
        .await
}

pub(crate) async fn boxes() -> bool {
    static FOUND: OnceCell<bool> = OnceCell::const_new();
    *FOUND
        .get_or_init(|| async {
            let tried = Command::new(BWRAP)
                .args([
                    "--unshare-all",
                    "--unshare-user",
                    "--ro-bind",
                    "/",
                    "/",
                    "true",
                ])
                .stderr(Stdio::null())
                .status()
                .await;
            overlays().await && tried.is_ok_and(|status| status.success())
        })
        .await
}

async fn duplicate(project: &Path, into: &Path, time: Duration) -> Result<(), String> {
    let failed = || "the project could not be copied into the sandbox".to_owned();
    let copying = Command::new("/usr/bin/cp")
        .args(["-a", "--reflink=auto", "--"])
        .arg(project)
        .arg(into)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .status();
    match time::timeout(time, copying).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        _ => Err(failed()),
    }
}

async fn limiter(scope: &Scope) -> Vec<OsString> {
    let flags = [
        "--user",
        "--scope",
        "--quiet",
        "--collect",
        "-p",
        "MemoryMax=4G",
        "-p",
        "MemorySwapMax=0",
        "--",
    ];
    let wrapped: Vec<OsString> = scope
        .program
        .iter()
        .chain(&flags)
        .map(OsString::from)
        .collect();
    if scope.works.load(Ordering::Relaxed) {
        return wrapped;
    }
    let Some((program, rest)) = wrapped.split_first() else {
        return Vec::new();
    };
    let works = time::timeout(
        Duration::from_secs(10),
        Command::new(program)
            .args(rest)
            .arg("/usr/bin/true")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status(),
    )
    .await;
    if !matches!(works, Ok(Ok(status)) if status.success()) {
        return Vec::new();
    }
    scope.works.store(true, Ordering::Relaxed);
    wrapped
}

struct Boxed<'a> {
    project: &'a Path,
    copy: Option<&'a Path>,
    under: Option<&'a Path>,
    downloads: Option<&'a Path>,
    scratch: &'a Scratch,
    home: Option<&'a Path>,
    secrets: &'a [PathBuf],
    replaced: &'a [(PathBuf, PathBuf)],
}

fn placed(set: Option<OsString>, own: Option<OsString>, home: &Path, usual: &str) -> PathBuf {
    let ours = own.is_some_and(|own| Path::new(&own) == home);
    set.map(PathBuf::from)
        .filter(|path| ours && path.is_absolute())
        .filter(|path| !home.starts_with(path.canonicalize().as_ref().unwrap_or(path)))
        .unwrap_or_else(|| home.join(usual))
}

fn programs(cargo: &Path, home: &Path) -> Vec<PathBuf> {
    let mut found = vec![cargo.join("bin"), home.join(".cargo/bin")];
    found.dedup();
    found.retain(|folder| folder.is_dir());
    found
}

fn sandbox(boxed: &Boxed<'_>) -> Vec<OsString> {
    let Boxed {
        project,
        copy,
        under,
        downloads,
        scratch,
        home,
        secrets,
        replaced,
    } = *boxed;
    let mut arguments: Vec<OsString> = Vec::new();
    let mut add = |parts: &[&std::ffi::OsStr]| {
        arguments.extend(parts.iter().map(|part| part.to_os_string()));
    };
    let inside = home.unwrap_or(Path::new("/tmp/home"));
    for flag in [
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--die-with-parent",
        "--new-session",
        "--clearenv",
    ] {
        add(&[flag.as_ref()]);
    }
    add(&["--cap-drop".as_ref(), "ALL".as_ref()]);
    let set = "--setenv".as_ref();
    add(&[set, "HOME".as_ref(), inside.as_os_str()]);
    add(&[set, "LANG".as_ref(), "C.UTF-8".as_ref()]);
    add(&["--ro-bind".as_ref(), "/usr".as_ref(), "/usr".as_ref()]);
    add(&["--ro-bind".as_ref(), "/etc".as_ref(), "/etc".as_ref()]);
    for name in ["bin", "sbin", "lib", "lib64"] {
        let target = format!("usr/{name}");
        if Path::new("/").join(&target).exists() {
            add(&[
                "--symlink".as_ref(),
                target.as_ref(),
                format!("/{name}").as_ref(),
            ]);
        }
    }
    add(&["--proc".as_ref(), "/proc".as_ref()]);
    add(&["--dev".as_ref(), "/dev".as_ref()]);
    let size = "--size".as_ref();
    let tmpfs = "--tmpfs".as_ref();
    add(&[size, GIB.to_string().as_ref(), tmpfs, "/tmp".as_ref()]);
    add(&[
        size,
        (GIB / 4).to_string().as_ref(),
        tmpfs,
        inside.as_os_str(),
    ]);
    let mut path = OsString::from("/usr/local/bin:/usr/bin");
    if let Some(home) = home {
        let own = || std::env::var_os("HOME");
        let cargo = placed(std::env::var_os("CARGO_HOME"), own(), home, ".cargo");
        let rustup = placed(std::env::var_os("RUSTUP_HOME"), own(), home, ".rustup");
        let programs = programs(&cargo, home);
        for folder in &programs {
            add(&["--ro-bind".as_ref(), folder.as_os_str(), folder.as_os_str()]);
            path.push(":");
            path.push(folder);
        }
        if !programs.is_empty() {
            add(&[set, "CARGO_HOME".as_ref(), cargo.as_os_str()]);
            if downloads.is_none() {
                add(&[set, "CARGO_NET_OFFLINE".as_ref(), "true".as_ref()]);
            }
            for kept in [cargo.join("registry"), cargo.join("git")] {
                if kept.is_dir() && copy.is_some() {
                    add(&["--ro-bind".as_ref(), kept.as_os_str(), kept.as_os_str()]);
                } else if kept.is_dir() {
                    add(&["--overlay-src".as_ref(), kept.as_os_str()]);
                    add(&["--tmp-overlay".as_ref(), kept.as_os_str()]);
                }
            }
        }
        if rustup.join("toolchains").is_dir() {
            for shown in ["toolchains", "settings.toml"].map(|name| rustup.join(name)) {
                if shown.exists() {
                    add(&["--ro-bind".as_ref(), shown.as_os_str(), shown.as_os_str()]);
                }
            }
            add(&[set, "RUSTUP_HOME".as_ref(), rustup.as_os_str()]);
        }
    }
    add(&[set, "PATH".as_ref(), path.as_os_str()]);
    if let Some(copy) = copy {
        add(&["--bind".as_ref(), copy.as_os_str(), project.as_os_str()]);
    } else {
        add(&["--overlay-src".as_ref(), project.as_os_str()]);
        if let Some(under) = under {
            add(&["--overlay-src".as_ref(), under.as_os_str()]);
        }
        add(&[
            "--overlay".as_ref(),
            scratch.0.join("upper").as_os_str(),
            scratch.0.join("work").as_os_str(),
            project.as_os_str(),
        ]);
    }
    let empty = scratch.0.join("empty");
    for secret in secrets {
        add(&["--ro-bind".as_ref(), empty.as_os_str(), secret.as_os_str()]);
    }
    for (held, over) in replaced {
        add(&["--ro-bind".as_ref(), held.as_os_str(), over.as_os_str()]);
    }
    if let Some(forward) = downloads {
        let ro = "--ro-bind".as_ref();
        add(&[ro, forward.as_os_str(), FORWARD.as_ref()]);
        add(&[ro, scratch.0.join("proxy").as_os_str(), SOCKET.as_ref()]);
        let through = format!("http://127.0.0.1:{PORT}");
        for name in ["HTTPS_PROXY", "https_proxy", "CARGO_HTTP_PROXY"] {
            add(&[set, name.as_ref(), through.as_ref()]);
        }
    }
    add(&["--chdir".as_ref(), project.as_os_str()]);
    arguments
}

fn free(folder: &Path) -> Option<u64> {
    let found = rustix::fs::statvfs(folder).ok()?;
    Some(found.f_bavail.saturating_mul(found.f_frsize))
}

fn nearly_full(folder: &Path, spare: u64) -> bool {
    free(folder).is_some_and(|free| free < spare)
}

async fn filled(folder: &Path, spare: u64) {
    let mut watch = time::interval(WATCH);
    while !nearly_full(folder, spare) {
        watch.tick().await;
    }
}

enum Drove {
    Ran(Ran),
    Unstarted(String),
}

async fn drive(arguments: Vec<OsString>, scratch: &Path, limits: Limits) -> Result<Drove, String> {
    let (program, rest) = arguments
        .split_first()
        .ok_or_else(|| "there is nothing to run".to_owned())?;
    let spawned = Command::new(program)
        .args(rest)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            return Ok(Drove::Unstarted(format!(
                "the sandbox did not start: {error}"
            )));
        }
    };
    let (Some(mut output), Some(mut errors)) = (child.stdout.take(), child.stderr.take()) else {
        return Err("the sandbox output cannot be read".to_owned());
    };
    let mut group = Group(child);
    let complaint = tokio::spawn(async move {
        let mut said = Vec::new();
        let mut chunk = [0; KEPT_LINE];
        while let Ok(read @ 1..) = errors.read(&mut chunk).await {
            let room = KEPT_LINE.saturating_sub(said.len());
            said.extend_from_slice(&chunk[..read.min(room)]);
        }
        String::from_utf8_lossy(&said).into_owned()
    });
    let filled = filled(scratch, limits.spare);
    tokio::pin!(filled);
    let deadline = Instant::now() + limits.time;
    let mut tail = Tail::default();
    let mut chunk = vec![0; 16 * 1024];
    let mut late = false;
    loop {
        tokio::select! {
            read = output.read(&mut chunk) => match read {
                Ok(0) | Err(_) => break,
                Ok(read) => tail.feed(&chunk[..read]),
            },
            () = time::sleep_until(deadline) => {
                late = true;
                break;
            }
            () = &mut filled => return Err(format!("{NEARLY_FULL} stopped")),
        }
    }
    let status = if late {
        None
    } else {
        time::timeout_at(deadline, group.0.wait()).await.ok()
    };
    let code = match status {
        Some(status) => status.ok().and_then(|status| status.code()),
        None => None,
    };
    drop(group);
    let (mut output, tally) = tail.finish();
    let Some(begun) = output
        .find(STARTED)
        .map(|at| at + STARTED.len())
        .or_else(|| tally.started.then_some(0))
    else {
        let said = time::timeout(Duration::from_secs(1), complaint).await;
        let said = said.ok().and_then(Result::ok).unwrap_or_default();
        let why = said.lines().next().unwrap_or("no reason was given");
        let why = format!("this computer does not allow the sandbox ({why})");
        return if late {
            Err(why)
        } else {
            Ok(Drove::Unstarted(why))
        };
    };
    output.drain(..begun);
    if matches!(code, Some(125..=127)) {
        return Err(format!(
            "the command, or a program it needs, is not inside the sandbox ({})",
            output.lines().last().unwrap_or("no message").trim()
        ));
    }
    Ok(Drove::Ran(Ran {
        unrun: None,
        code,
        tests: tally.tests,
        failed: tally.failed,
        disturbed: false,
        output,
        draft: None,
        mark: None,
        unlimited: false,
    }))
}

#[derive(Default)]
struct Tail {
    kept: Vec<u8>,
    line: Vec<u8>,
    tally: parse::Tally,
}

impl Tail {
    fn feed(&mut self, bytes: &[u8]) {
        for byte in bytes {
            if *byte == b'\n' {
                self.tally.line(&String::from_utf8_lossy(&self.line));
                self.line.clear();
            } else if self.line.len() < KEPT_LINE {
                self.line.push(*byte);
            }
        }
        self.kept.extend_from_slice(bytes);
        if self.kept.len() > 2 * KEPT_OUTPUT {
            self.kept.drain(..self.kept.len() - KEPT_OUTPUT);
        }
    }

    fn finish(mut self) -> (String, parse::Tally) {
        if !self.line.is_empty() {
            self.tally.line(&String::from_utf8_lossy(&self.line));
        }
        let from = self.kept.len().saturating_sub(KEPT_OUTPUT);
        (
            String::from_utf8_lossy(&self.kept[from..]).into_owned(),
            self.tally,
        )
    }
}

struct Scratch(PathBuf);

impl Scratch {
    fn new(data: &Path) -> Result<Self, String> {
        let folder = data.join(FOLDERS).join(uuid::Uuid::now_v7().to_string());
        let scratch = Self(folder);
        let made = |part: &str| {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(scratch.0.join(part))
        };
        made("upper")
            .and_then(|()| made("work"))
            .and_then(|()| fs::write(scratch.0.join("empty"), []))
            .map_err(|error| format!("Ren could not prepare the sandbox: {error}"))?;
        Ok(scratch)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        remove(&self.0);
    }
}

fn remove(folder: &Path) {
    let mut pending = vec![folder.to_path_buf()];
    while let Some(next) = pending.pop() {
        let _ = fs::set_permissions(&next, fs::Permissions::from_mode(0o700));
        let Ok(entries) = fs::read_dir(&next) else {
            continue;
        };
        pending.extend(
            entries
                .flatten()
                .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
                .map(|entry| entry.path()),
        );
    }
    if let Err(error) = fs::remove_dir_all(folder)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove a sandbox folder");
    }
}

struct Survey {
    secrets: Vec<PathBuf>,
    files: Vec<PathBuf>,
    mark: u64,
}

pub(crate) async fn mark(project: &Path) -> Option<u64> {
    survey(project).await.ok().map(|found| found.mark)
}

async fn survey(project: &Path) -> Result<Survey, String> {
    let project = project.to_path_buf();
    tokio::task::spawn_blocking(move || walk(&project))
        .await
        .map_err(|_| "the project could not be looked through".to_owned())?
}

fn walk(project: &Path) -> Result<Survey, String> {
    let mut pending = vec![(project.to_path_buf(), false)];
    let mut secrets = Vec::new();
    let mut seen = Vec::new();
    let mut files = Vec::new();
    let mut visited = 0;
    while let Some((folder, tucked)) = pending.pop() {
        let Ok(entries) = fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES {
                return Err("the project has too many files to watch".to_owned());
            }
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(found) = entry.metadata() else {
                continue;
            };
            if found.is_dir() {
                if name == ".git" {
                    let config = entry.path().join("config");
                    if config.is_file() {
                        secrets.push(config);
                    }
                } else if !GENERATED.contains(&&*name) {
                    let inside = tucked || (name.starts_with('.') && !hide::folder(&name));
                    pending.push((entry.path(), inside));
                }
                continue;
            }
            let kept_apart = folder.file_name().and_then(|n| n.to_str());
            let private = holds_secrets(&name)
                || PRIVATE.contains(&&*name)
                || kept_apart.is_some_and(hide::folder)
                || (!tucked && hide::file(&name));
            if found.is_file() && private {
                if secrets.len() >= MAX_MASKED {
                    return Err("the project has too many secret files to hide".to_owned());
                }
                secrets.push(entry.path());
            } else if found.is_file() {
                files.push(entry.path());
            }
            seen.push((entry.path(), found.len(), found.modified().ok()));
        }
    }
    seen.sort();
    secrets.sort();
    files.sort();
    let mut hasher = DefaultHasher::new();
    seen.hash(&mut hasher);
    Ok(Survey {
        secrets,
        files,
        mark: hasher.finish(),
    })
}
