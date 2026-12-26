//! File access confined to the workspace root.
//!
//! Paths are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, so the kernel itself
//! refuses escapes without a check-then-open race. Hidden and credential-like names are refused.

mod edit;
mod ignore;
mod known;
mod mask;
mod stream;

pub(crate) use edit::{CHANGED, Standing, temporary};
pub use edit::{Change, Staged};
use protocol::FileHit;
use regex::bytes::{Regex, RegexBuilder};
use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, ResolveFlags, openat2};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Read, Seek},
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const WINDOW: usize = 32 * 1024;
const HEADER_ROOM: usize = 256;
const SHOWN: usize = 200;
const LEAD: usize = 60;
const MAX_ENTRIES: usize = 500;
const MAX_MATCHES: usize = 100;
const MAX_VISITED: usize = 200_000;
const MAX_SCANNERS: usize = 8;
const SKIMMED_WHOLE: u64 = 1024 * 1024;
const MAX_DEPTH: usize = 12;
const MAX_HITS: usize = 30;
pub(crate) const MAX_REFERENCES: usize = 5;
const GENERATED: [&str; 6] = [
    "target",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    "venv",
];
const MOST_NAMED: usize = 5;
const SWEPT: usize = 256 * 1024;
const OVERLAP: usize = 16 * 1024;
const SEARCH_TIME: Duration = Duration::from_secs(8);
pub(crate) const MISSING: &str = "no such file or directory";
const SECRET_SUFFIXES: [&str; 7] = [".pem", ".key", ".p12", ".pfx", ".keystore", ".jks", ".kdbx"];
const SECRET_PREFIXES: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "credentials"];

/// Rules out files that cannot contain the query before reading them line by line.
fn skim(query: &str, fold: bool) -> Option<Regex> {
    if fold && !query.is_ascii() {
        return None;
    }
    RegexBuilder::new(&regex::escape(query))
        .unicode(!fold)
        .case_insensitive(fold)
        .build()
        .ok()
}

fn forbidden(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || known::secret_settings(&lower)
        || SECRET_SUFFIXES.iter().any(|s| lower.ends_with(s))
        || SECRET_PREFIXES.iter().any(|p| lower.starts_with(p))
}

pub(crate) fn expand(path: &str) -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match (path.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            home.join(rest.trim_start_matches('/'))
        }
        _ => PathBuf::from(path),
    }
}

pub(crate) fn full(root: &Path, path: &str) -> PathBuf {
    let path = expand(path);
    if !path.components().any(|part| part == Component::ParentDir) {
        return path;
    }
    let mut full = PathBuf::new();
    for part in root.join(&path).components() {
        match part {
            Component::ParentDir => {
                full.pop();
            }
            Component::CurDir => {}
            other => full.push(other),
        }
    }
    full
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Place {
    pub folder: String,
    pub target: String,
}

pub(crate) fn place_of(path: &Path) -> Option<Place> {
    let target = std::fs::canonicalize(path).ok()?;
    let folder = if target.is_dir() {
        target.clone()
    } else {
        target.parent()?.to_path_buf()
    };
    let home = std::env::var_os("HOME").and_then(|home| std::fs::canonicalize(home).ok());
    let broad = folder.parent().is_none() || home.is_some_and(|home| home.starts_with(&folder));
    let hidden = folder.components().any(|part| match part {
        Component::Normal(name) => name.to_str().is_none_or(forbidden),
        _ => false,
    });
    let kernel = ["/proc", "/sys", "/dev"]
        .iter()
        .any(|top| folder.starts_with(top));
    if broad || hidden || kernel {
        return None;
    }
    Some(Place {
        folder: folder.into_os_string().into_string().ok()?,
        target: target.into_os_string().into_string().ok()?,
    })
}

pub(crate) fn outside(root: &Path, arguments: &str) -> Option<Place> {
    let arguments: serde_json::Value = serde_json::from_str(arguments).ok()?;
    let path = full(root, arguments.get("path")?.as_str()?);
    if !path.is_absolute() || path.starts_with(root) {
        return None;
    }
    place_of(&path).filter(|place| !Path::new(&place.folder).starts_with(root))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Allowed {
    pub folders: Vec<PathBuf>,
    pub once: Vec<(String, PathBuf)>,
}

/// Says which file was opened, when it is not the one named.
fn noted(note: Option<String>, text: String) -> String {
    match note {
        Some(note) => format!("{note}\n{text}"),
        None => text,
    }
}

#[derive(Default)]
struct Skipped {
    ignored: bool,
    folders: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Sandbox {
    root: PathBuf,
    /// Ren's own data, which is never readable even if it lies inside the root.
    excluded: PathBuf,
    known: Arc<OnceLock<Option<Regex>>>,
    allowed: Arc<Allowed>,
}

impl Sandbox {
    pub fn new(root: PathBuf, excluded: PathBuf) -> Self {
        Self {
            root,
            excluded,
            allowed: Arc::default(),
            known: Arc::default(),
        }
    }

    fn known(&self) -> Option<&Regex> {
        self.known
            .get_or_init(|| known::pattern(&self.hidden_texts()))
            .as_ref()
    }

    fn hidden_texts(&self) -> Vec<String> {
        let mut texts = Vec::new();
        let mut pending = vec![(PathBuf::from("."), 0)];
        let mut visited = 0;
        while let Some((directory, depth)) = pending.pop() {
            let Ok(opened) = self.open(&directory) else {
                continue;
            };
            let Ok(entries) = Dir::read_from(&opened) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(name) = entry.file_name().to_str() else {
                    continue;
                };
                visited += 1;
                if visited > known::MAX_VISITED || texts.len() >= known::MAX_FILES {
                    return texts;
                }
                let child = if directory == Path::new(".") {
                    PathBuf::from(name)
                } else {
                    directory.join(name)
                };
                match entry.file_type() {
                    FileType::Directory
                        if depth < known::MAX_DEPTH
                            && name != ".git"
                            && !GENERATED.contains(&name) =>
                    {
                        pending.push((child, depth + 1));
                    }
                    FileType::RegularFile if known::holds_secrets(name) => {
                        let mut text = String::new();
                        if let Ok(file) = self.open(&child)
                            && file
                                .take(known::MAX_FILE_BYTES)
                                .read_to_string(&mut text)
                                .is_ok()
                        {
                            texts.push(text);
                        }
                    }
                    _ => {}
                }
            }
        }
        texts
    }

    pub(crate) fn evidence_path(&self, path: &str) -> Result<(&Path, PathBuf), String> {
        Ok((&self.root, self.relative(path)?))
    }

    pub(crate) fn evidence_bytes(&self, relative: &Path) -> Result<Vec<u8>, String> {
        let mut file = self.open(relative)?;
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() || metadata.len() > MAX_FILE_BYTES {
            return Err("evidence must be a regular file no larger than 2 MiB".to_owned());
        }
        let mut bytes = Vec::new();
        file.by_ref()
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err("evidence exceeded 2 MiB while being read".to_owned());
        }
        let current = file.metadata().map_err(|error| error.to_string())?;
        if (
            current.len(),
            current.mtime(),
            current.mtime_nsec(),
            current.ctime(),
            current.ctime_nsec(),
        ) != (
            metadata.len(),
            metadata.mtime(),
            metadata.mtime_nsec(),
            metadata.ctime(),
            metadata.ctime_nsec(),
        ) {
            return Err("the evidence file changed while it was read".to_owned());
        }
        Ok(bytes)
    }

    /// Validates a requested path and returns it relative to the root.
    fn relative(&self, path: &str) -> Result<PathBuf, String> {
        let expanded = full(&self.root, path);
        let requested = expanded.as_path();
        // Models often send absolute paths inside the workspace.
        let requested = requested.strip_prefix(&self.root).unwrap_or(requested);
        let mut relative = PathBuf::new();
        for component in requested.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(name) if !name.to_str().is_none_or(forbidden) => {
                    relative.push(name);
                }
                Component::Normal(_) => {
                    return Err("hidden and credential files are not readable".to_owned());
                }
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err("path must stay inside the workspace".to_owned());
                }
            }
        }
        if self.root.join(&relative).starts_with(&self.excluded) {
            return Err("Ren's own data is not readable".to_owned());
        }
        if relative.as_os_str().is_empty() {
            relative.push(".");
        }
        Ok(relative)
    }

    fn open(&self, relative: &Path) -> Result<File, String> {
        let root = openat2(
            CWD,
            &self.root,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map_err(|error| match error {
            rustix::io::Errno::LOOP => {
                "the project folder is now a link, which is not followed".to_owned()
            }
            other => format!("cannot open the workspace: {other}"),
        })?;
        // NONBLOCK keeps a FIFO from hanging the open.
        openat2(
            &root,
            relative,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map(File::from)
        .map_err(|error| match error {
            rustix::io::Errno::LOOP => "symbolic links are not followed".to_owned(),
            rustix::io::Errno::NOENT => MISSING.to_owned(),
            other => format!("cannot open: {other}"),
        })
    }

    /// The requested path, or the only readable one that differs from it in capitals alone.
    fn locate(&self, path: &str) -> Result<(PathBuf, Option<String>), String> {
        let requested = self.relative(path)?;
        match self.open(&requested) {
            Err(error) if error == MISSING => {}
            _ => return Ok((requested, None)),
        }
        let mut found = PathBuf::new();
        for component in requested.components() {
            let wanted = component.as_os_str().to_string_lossy();
            let parent = if found.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &found
            };
            let lower = wanted.to_lowercase();
            let mut names: Vec<String> = self
                .entries(parent)
                .map_err(|_| MISSING.to_owned())?
                .into_iter()
                .map(|(name, _)| name)
                .filter(|name| name.to_lowercase() == lower)
                .collect();
            if let Some(exact) = names.iter().position(|name| *name == wanted) {
                names = vec![names.swap_remove(exact)];
            }
            match names.as_slice() {
                [name] => found.push(name),
                [] => return Err(MISSING.to_owned()),
                _ => {
                    return Err(format!(
                        "{MISSING}; did you mean one of: {}",
                        names.join(", ")
                    ));
                }
            }
        }
        let note = format!("[no `{path}`; this is `{}`]", found.display());
        Ok((found, Some(note)))
    }

    fn text(file: File) -> Result<String, String> {
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_owned());
        }
        if metadata.len() > MAX_FILE_BYTES {
            return Err("file is larger than 2 MiB".to_owned());
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.contains(&0) {
            return Err("binary file".to_owned());
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    pub(super) fn read(
        &self,
        path: &str,
        offset: Option<usize>,
        limit: Option<usize>,
        byte: Option<u64>,
        room: usize,
    ) -> Result<String, String> {
        let (found, note) = self.locate(path)?;
        let file = self.open(&found)?;
        let before = file.metadata().map_err(|e| e.to_string())?;
        if !before.is_file() {
            return Err("not a regular file".to_owned());
        }
        if byte.is_some() || before.len() > MAX_FILE_BYTES {
            let from = byte.map_or_else(
                || stream::From::Line(offset.unwrap_or(1).max(1)),
                stream::From::Byte,
            );
            let room = room.saturating_sub(HEADER_ROOM).clamp(1, WINDOW);
            let text =
                stream::window(&file, from, limit.unwrap_or(usize::MAX), room, self.known())?;
            let after = file.metadata().map_err(|e| e.to_string())?;
            if (after.len(), after.mtime(), after.mtime_nsec())
                != (before.len(), before.mtime(), before.mtime_nsec())
            {
                return Err("the file changed while it was read; read it again".to_owned());
            }
            return Ok(noted(note, text));
        }
        let mut bytes = Self::text(file)?.into_bytes();
        let masked = mask::mask(&mut bytes, self.known());
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if offset.is_some() || limit.is_some() {
            text = text
                .lines()
                .skip(offset.unwrap_or(1).saturating_sub(1))
                .take(limit.unwrap_or(usize::MAX))
                .collect::<Vec<_>>()
                .join("\n");
        }
        if masked {
            text = format!("{}\n{text}", mask::NOTE);
        }
        Ok(noted(note, text))
    }

    /// Readable entries of a directory as `(name, is_directory)`, sorted.
    fn entries(&self, relative: &Path) -> Result<Vec<(String, bool)>, String> {
        let directory = self.open(relative)?;
        let mut entries = Vec::new();
        for entry in Dir::read_from(&directory).map_err(|_| "not a directory".to_owned())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let Ok(name) = entry.file_name().to_str() else {
                continue;
            };
            let is_directory = match entry.file_type() {
                FileType::Directory => true,
                FileType::RegularFile => false,
                _ => continue,
            };
            if !forbidden(name)
                && !self
                    .root
                    .join(relative)
                    .join(name)
                    .starts_with(&self.excluded)
            {
                entries.push((name.to_owned(), is_directory));
            }
        }
        entries.sort();
        Ok(entries)
    }

    pub(super) fn list(&self, path: &str) -> Result<String, String> {
        let (found, note) = self.locate(path)?;
        let entries = self.entries(&found)?;
        let total = entries.len();
        let mut output: Vec<String> = entries
            .into_iter()
            .take(MAX_ENTRIES)
            .map(|(name, directory)| if directory { name + "/" } else { name })
            .collect();
        if total > MAX_ENTRIES {
            output.push(format!("[{} more entries]", total - MAX_ENTRIES));
        }
        let output = if output.is_empty() {
            "(empty)".to_owned()
        } else {
            output.join("\n")
        };
        Ok(noted(note, output))
    }

    fn rules_in(&self, directory: &Path, chain: &mut ignore::Chain) {
        let path = if directory == Path::new(".") {
            PathBuf::from(".gitignore")
        } else {
            directory.join(".gitignore")
        };
        let mut text = String::new();
        if let Ok(file) = self.open(&path)
            && file.metadata().is_ok_and(|m| m.is_file())
            && file
                .take(ignore::MAX_BYTES)
                .read_to_string(&mut text)
                .is_ok()
        {
            chain.extend(ignore::Ignore::parse(directory.to_path_buf(), &text));
        }
    }

    fn walk(
        &self,
        start: PathBuf,
        mut skipped: Option<&mut Skipped>,
        mut visit: impl FnMut(&Path) -> bool,
    ) -> Result<bool, String> {
        let started = Instant::now();
        let mut pending = vec![(start, 0, ignore::Chain::new())];
        let mut visited = 0;
        while let Some((directory, depth, mut chain)) = pending.pop() {
            if skipped.is_some() {
                self.rules_in(&directory, &mut chain);
            }
            for (name, is_directory) in self.entries(&directory)? {
                visited += 1;
                if visited > MAX_VISITED || started.elapsed() > SEARCH_TIME {
                    return Ok(false);
                }
                let child = if directory == Path::new(".") {
                    PathBuf::from(&name)
                } else {
                    directory.join(&name)
                };
                if let Some(skipped) = skipped.as_deref_mut()
                    && ignore::ignored(&chain, &child, is_directory)
                {
                    skipped.ignored = true;
                    continue;
                }
                if is_directory {
                    if depth < MAX_DEPTH && !GENERATED.contains(&name.as_str()) {
                        pending.push((child, depth + 1, chain.clone()));
                    } else if let Some(skipped) = skipped.as_deref_mut() {
                        skipped.folders.push(format!("{}/", child.display()));
                    }
                } else if !visit(&child) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(crate) fn is_present(&self) -> bool {
        self.root.is_dir()
    }

    pub(crate) fn allowing(&self, allowed: Allowed) -> Self {
        Self {
            allowed: Arc::new(allowed),
            ..self.clone()
        }
    }

    pub(crate) fn mounted(&self, tool: &str, path: &str) -> Option<(PathBuf, String, Self)> {
        let path = full(&self.root, path);
        if !path.is_absolute() || path.starts_with(&self.root) {
            return None;
        }
        let path = std::fs::canonicalize(&path)
            .ok()
            .or_else(|| {
                let parent = std::fs::canonicalize(path.parent()?).ok()?;
                Some(parent.join(path.file_name()?))
            })
            .unwrap_or(path);
        let held = self.allowed.folders.iter().find(|h| path.starts_with(h));
        let folder = match held {
            Some(folder) => folder.clone(),
            None => {
                let mut once = self.allowed.once.iter();
                once.find(|(asked, target)| asked == tool && *target == path)?;
                if path.is_dir() {
                    path.clone()
                } else {
                    path.parent()?.to_path_buf()
                }
            }
        };
        let rest = path.strip_prefix(&folder).ok()?.to_str()?;
        let rest = if rest.is_empty() { "." } else { rest };
        let inner = Self::new(folder.clone(), self.excluded.clone());
        Some((folder, rest.to_owned(), inner))
    }

    pub(crate) fn reaches(&self, tool: &str, path: &str) -> bool {
        let full = full(&self.root, path);
        !full.is_absolute()
            || full.starts_with(&self.root)
            || self
                .mounted(tool, path)
                .is_some_and(|(_, _, inner)| inner.is_present())
    }

    pub(crate) fn folders(&self, tool: &str, path: &str, limit: usize) -> (Vec<PathBuf>, bool) {
        if let Some((_, rest, inner)) = self.mounted(tool, path) {
            return inner.folders(tool, &rest, limit);
        }
        let deep = tool == "search_files";
        let Ok(mut start) = self.relative(path) else {
            return (Vec::new(), true);
        };
        if let Ok((found, _)) = self.locate(path) {
            start = found;
        }
        let is_folder = |at: &Path| {
            self.open(at)
                .and_then(|file| file.metadata().map_err(|e| e.to_string()))
                .is_ok_and(|m| m.is_dir())
        };
        while !is_folder(&start) {
            if start == Path::new(".") || !start.pop() {
                return (Vec::new(), false);
            }
            if start.as_os_str().is_empty() {
                start.push(".");
            }
        }
        let mut found = Vec::new();
        let mut pending = vec![(start, 0, ignore::Chain::new())];
        while let Some((directory, depth, mut chain)) = pending.pop() {
            if found.len() >= limit {
                return (found, false);
            }
            found.push(if directory == Path::new(".") {
                self.root.clone()
            } else {
                self.root.join(&directory)
            });
            if !deep {
                continue;
            }
            self.rules_in(&directory, &mut chain);
            let Ok(entries) = self.entries(&directory) else {
                continue;
            };
            for (name, is_directory) in entries {
                if !is_directory || depth >= MAX_DEPTH || GENERATED.contains(&name.as_str()) {
                    continue;
                }
                let child = if directory == Path::new(".") {
                    PathBuf::from(&name)
                } else {
                    directory.join(&name)
                };
                if !ignore::ignored(&chain, &child, true) {
                    pending.push((child, depth + 1, chain.clone()));
                }
            }
        }
        (found, true)
    }

    /// Every file under `start` in the order it is searched, and whether that is all of them.
    fn files(
        &self,
        start: PathBuf,
        skipped: Option<&mut Skipped>,
    ) -> Result<(Vec<PathBuf>, bool), String> {
        let mut files = Vec::new();
        let complete = self.walk(start, skipped, |child| {
            files.push(child.to_path_buf());
            true
        })?;
        Ok((files, complete))
    }

    /// Looks through files on several threads and keeps the first `limit` results in file order.
    fn scan<T: Send>(
        files: &[PathBuf],
        limit: usize,
        deadline: Instant,
        look: impl Fn(&Path) -> Vec<T> + Sync,
    ) -> (Vec<T>, bool) {
        let (next, count) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let work = || {
            let mut kept = Vec::new();
            while count.load(Ordering::Relaxed) < limit && Instant::now() < deadline {
                let at = next.fetch_add(1, Ordering::Relaxed);
                let Some(file) = files.get(at) else { break };
                let found = look(file);
                if !found.is_empty() {
                    count.fetch_add(found.len(), Ordering::Relaxed);
                    kept.push((at, found));
                }
            }
            kept
        };
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZero::get);
        let scanners = (cores / 2).clamp(1, MAX_SCANNERS).min(files.len().max(1));
        let mut kept = std::thread::scope(|scope| {
            let others: Vec<_> = (1..scanners).map(|_| scope.spawn(work)).collect();
            let mut kept = work();
            kept.extend(
                others
                    .into_iter()
                    .flat_map(|other| other.join().unwrap_or_default()),
            );
            kept
        });
        kept.sort_unstable_by_key(|(at, _)| *at);
        let complete = next.load(Ordering::Relaxed) >= files.len() && Instant::now() < deadline;
        let found: Vec<T> = kept.into_iter().flat_map(|(_, found)| found).collect();
        let complete = complete && found.len() <= limit;
        (found.into_iter().take(limit).collect(), complete)
    }

    fn matching(
        &self,
        path: &Path,
        query: &str,
        fold: bool,
        skim: Option<&Regex>,
        deadline: Instant,
        mut found: impl FnMut(usize, u64, String) -> bool,
    ) -> Result<(), String> {
        let mut file = self.open(path)?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_owned());
        }
        if let Some(skim) = skim.filter(|_| metadata.len() <= SKIMMED_WHOLE) {
            let mut whole = Vec::with_capacity(metadata.len() as usize + 1);
            file.by_ref()
                .take(SKIMMED_WHOLE)
                .read_to_end(&mut whole)
                .map_err(|e| e.to_string())?;
            if !skim.is_match(&whole) {
                return Ok(());
            }
            file.rewind().map_err(|e| e.to_string())?;
        }
        let mut carried: Vec<u8> = Vec::new();
        let mut matched = 0;
        let mut failed = None;
        stream::pieces(&file, |piece| {
            let carry = carried.len();
            carried.extend_from_slice(piece.bytes);
            let seek = |text: &str| {
                if fold {
                    text.to_lowercase().find(query)
                } else {
                    text.find(query)
                }
            };
            let mut shown = std::borrow::Cow::Borrowed(&carried[..]);
            if seek(&String::from_utf8_lossy(&carried)).is_some() {
                let start = piece.at.saturating_sub(carry as u64);
                if let Err(error) = stream::masked(&file, start, shown.to_mut(), self.known()) {
                    failed = Some(error);
                    return false;
                }
            }
            let text = String::from_utf8_lossy(&shown);
            let hit = seek(&text);
            let mut more = Instant::now() < deadline;
            if let Some(hit) = hit.filter(|_| matched != piece.line) {
                matched = piece.line;
                let line = text.trim();
                let excerpt = if line.len() <= SHOWN {
                    line.to_owned()
                } else {
                    let lead = text.len() - text.trim_start().len();
                    let from = line.floor_char_boundary(hit.saturating_sub(lead + LEAD));
                    line[from..].chars().take(SHOWN).collect()
                };
                let at = (piece.at + stream::byte_of(&shown, hit)).saturating_sub(carry as u64);
                more &= found(piece.line, at, excerpt);
            }
            carried = if piece.ends_line {
                Vec::new()
            } else {
                carried.split_off(carried.len().saturating_sub(query.len().max(SHOWN)))
            };
            more
        })?;
        failed.map_or(Ok(()), Err)
    }

    pub(super) fn search(&self, query: &str, path: &str) -> Result<String, String> {
        if query.is_empty() {
            return Err("query must not be empty".to_owned());
        }
        let (found, _) = self.locate(path)?;
        let deadline = Instant::now() + SEARCH_TIME;
        let file = self.open(&found)?;
        let fold = !query.chars().any(char::is_uppercase);
        let skim = skim(query, fold);
        let mut skipped = Skipped::default();
        let failed = Mutex::new(BTreeMap::new());
        let (files, listed) = if file.metadata().is_ok_and(|m| m.is_file()) {
            (vec![found], true)
        } else {
            self.files(found, Some(&mut skipped))?
        };
        let (mut matches, scanned) = Self::scan(&files, MAX_MATCHES, deadline, |child| {
            let mut here = Vec::new();
            let looked = self.matching(
                child,
                query,
                fold,
                skim.as_ref(),
                deadline,
                |number, at, line| {
                    let place = if line.len() >= SHOWN {
                        format!("{number} (byte {at})")
                    } else {
                        number.to_string()
                    };
                    here.push(format!("{}:{place}: {line}", child.display()));
                    here.len() < MAX_MATCHES
                },
            );
            if let (Err(problem), Ok(mut failed)) = (looked, failed.lock()) {
                failed.insert(child.display().to_string(), problem);
            }
            here
        });
        let complete = listed && scanned;
        let failed = failed.into_inner().unwrap_or_default();
        let mut left: Vec<String> = failed
            .into_iter()
            .filter(|(_, problem)| matches.is_empty() || problem != "binary file")
            .map(|(file, problem)| format!("{file} ({problem})"))
            .collect();
        if matches.is_empty() {
            left.append(&mut skipped.folders);
            matches.push(if skipped.ignored {
                "no matches (files listed in .gitignore were not searched)".to_owned()
            } else {
                "no matches".to_owned()
            });
        }
        if !complete {
            matches.push("[search stopped at its limit; narrow the path]".to_owned());
        }
        if !left.is_empty() {
            let more = left.len().saturating_sub(MOST_NAMED);
            left.truncate(MOST_NAMED);
            if more > 0 {
                left.push(format!("{more} more"));
            }
            matches.push(format!("[not searched: {}]", left.join(", ")));
        }
        Ok(matches.join("\n"))
    }

    pub(crate) fn sweep(
        &self,
        path: &str,
        mut each: impl FnMut(&str, usize) -> bool,
    ) -> Result<bool, String> {
        if let Some((_, rest, inner)) = self.mounted("read_file", path) {
            return inner.sweep(&rest, each);
        }
        let (found, _) = self.locate(path)?;
        let file = self.open(&found)?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("not a regular file".to_owned());
        }
        let deadline = Instant::now() + SEARCH_TIME;
        let (mut held, mut start, mut overlap) = (Vec::new(), 0, 0);
        let mut show = |held: &[u8], start: u64, overlap: usize| {
            let mut shown = held.to_vec();
            stream::masked(&file, start, &mut shown, self.known())?;
            let skip = String::from_utf8_lossy(&shown[..overlap]).len();
            Ok::<_, String>(each(&String::from_utf8_lossy(&shown), skip))
        };
        let mut failed = None;
        let ended = stream::pieces(&file, |piece| {
            held.extend_from_slice(piece.bytes);
            if held.len() < SWEPT || !piece.ends_line {
                return held.len() < MAX_FILE_BYTES as usize;
            }
            match show(&held, start, overlap) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(error) => {
                    failed = Some(error);
                    return false;
                }
            }
            let tail = held.len() - OVERLAP;
            let lines = held[tail..].iter().position(|byte| *byte == b'\n');
            let dropped = lines.map_or(held.len(), |at| tail + at + 1);
            held.drain(..dropped);
            start += dropped as u64;
            overlap = held.len();
            Instant::now() < deadline
        })?;
        if let Some(error) = failed {
            return Err(error);
        }
        if ended && held.len() > overlap {
            show(&held, start, overlap)?;
        }
        Ok(ended)
    }

    pub fn find(&self, query: &str, contents: bool) -> Vec<FileHit> {
        let query = query.trim().to_lowercase();
        let deadline = Instant::now() + SEARCH_TIME;
        let Ok((files, _)) = self.files(PathBuf::from("."), None) else {
            return Vec::new();
        };
        let mut named: Vec<String> = files
            .iter()
            .map(|child| child.display().to_string())
            .filter(|path| {
                let lower = path.to_lowercase();
                query.split_whitespace().all(|word| lower.contains(word))
            })
            .collect();
        let skim = skim(&query, true);
        let inside = if contents && query.chars().count() >= 3 {
            let files = self
                .files(PathBuf::from("."), Some(&mut Skipped::default()))
                .map_or_else(|_| Vec::new(), |(files, _)| files);
            Self::scan(&files, MAX_HITS, deadline, |child| {
                let mut hit = Vec::new();
                let _ = self.matching(
                    child,
                    &query,
                    true,
                    skim.as_ref(),
                    deadline,
                    |number, _, line| {
                        hit.push(FileHit {
                            path: child.display().to_string(),
                            line: u32::try_from(number).ok(),
                            excerpt: line.chars().take(120).collect(),
                        });
                        false
                    },
                );
                hit
            })
            .0
        } else {
            Vec::new()
        };
        let base = |path: &str| path.rsplit('/').next().unwrap_or(path).to_lowercase();
        named.sort_by_key(|path| (!base(path).starts_with(&query), path.len(), path.clone()));
        named
            .into_iter()
            .take(MAX_HITS)
            .map(|path| FileHit {
                path,
                line: None,
                excerpt: String::new(),
            })
            .chain(inside)
            .collect()
    }

    pub fn measure(&self, reference: &Reference) -> Result<(u64, u32), String> {
        let (found, _) = self.locate(&reference.path)?;
        let file = self.open(&found)?;
        let skip = reference.from.map_or(0, |from| from.saturating_sub(1)) as usize;
        let take = match (reference.from, reference.to) {
            (Some(from), Some(to)) => to.saturating_sub(from) as usize + 1,
            _ => usize::MAX,
        };
        let large = file.metadata().is_ok_and(|m| m.len() > MAX_FILE_BYTES);
        if large && reference.from.is_none() {
            return Err("file is larger than 2 MiB; name a line range".to_owned());
        }
        let (mut bytes, mut lines) = (0, 0);
        if large {
            stream::pieces(&file, |piece| {
                if piece.line > skip {
                    bytes += piece.bytes.len() as u64;
                    lines += u32::from(piece.ends_line);
                }
                piece.line <= skip.saturating_add(take) && bytes <= MAX_FILE_BYTES
            })?;
        } else {
            for line in Self::text(file)?.lines().skip(skip).take(take) {
                bytes += line.len() as u64 + 1;
                lines += 1;
            }
        }
        if lines == 0 && reference.from.is_some() {
            return Err("the file has no such lines".to_owned());
        }
        Ok((bytes, lines))
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reference {
    pub path: String,
    pub from: Option<u32>,
    pub to: Option<u32>,
}

impl Reference {
    pub fn label(&self) -> String {
        match (self.from, self.to) {
            (Some(from), Some(to)) if from != to => format!("{} lines {from}-{to}", self.path),
            (Some(from), _) => format!("{} line {from}", self.path),
            _ => self.path.clone(),
        }
    }

    pub fn arguments(&self) -> serde_json::Value {
        let mut arguments = serde_json::json!({ "path": self.path });
        if let Some(from) = self.from {
            arguments["offset"] = from.into();
            arguments["limit"] = (self.to.unwrap_or(from).saturating_sub(from) + 1).into();
        }
        arguments
    }
}

pub fn references(text: &str) -> Vec<Reference> {
    let mut found: Vec<Reference> = Vec::new();
    for word in text.split_whitespace() {
        let Some(word) = word.strip_prefix('@') else {
            continue;
        };
        let word = word.trim_end_matches(['.', ',', ':', ';', '!', '?', ')']);
        let (path, range) = word
            .split_once('#')
            .map_or((word, None), |(path, range)| (path, Some(range)));
        if !(path.contains(['.', '/']) || range.is_some()) || path.is_empty() {
            continue;
        }
        let mut numbers = range.unwrap_or_default().splitn(2, '-');
        let mut number = || {
            numbers
                .next()
                .and_then(|n| n.trim_start_matches('L').parse::<u32>().ok())
                .filter(|n| *n > 0)
        };
        let from = number();
        let to = number().filter(|to| from.is_some_and(|from| *to >= from));
        let reference = Reference {
            path: path.to_owned(),
            from,
            to: to.or(from),
        };
        if !found.contains(&reference) {
            found.push(reference);
        }
        if found.len() > MAX_REFERENCES {
            break;
        }
    }
    found
}

pub(crate) fn hidden(text: &str) -> String {
    let mut bytes = text.as_bytes().to_vec();
    mask::mask(&mut bytes, None);
    String::from_utf8_lossy(&bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn kernel_folders_are_never_offered() {
        for path in [
            "/proc/self/environ",
            "/proc/self/status",
            "/sys/class",
            "/dev/shm",
        ] {
            assert_eq!(place_of(Path::new(path)), None, "{path}");
        }
    }

    #[test]
    fn settings_files_are_read_as_written_and_source_files_are_not_mistaken_for_them() -> TestResult
    {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir_all(root.join(".secrets"))?;
        fs::write(root.join("credentials.rs"), "pub token: SecretString,\n")?;
        fs::write(
            root.join(".env"),
            "A_TOKEN=\"abc12345XY\" # prod\nB = sp4ced-value-99\n",
        )?;
        fs::write(
            root.join(".secrets/credentials"),
            "key = in1-hidden-folder\n",
        )?;
        let text = "let t: SecretString; abc12345XY sp4ced-value-99 in1-hidden-folder\n";
        fs::write(root.join("app.rs"), text)?;
        let sandbox = Sandbox::new(root, temp.path().join("data"));
        let shown = sandbox.read("app.rs", None, None, None, 4096)?;
        assert!(shown.contains("SecretString"), "{shown}");
        for secret in ["abc12345XY", "sp4ced-value", "in1-hidden"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        Ok(())
    }

    #[test]
    fn a_failed_search_never_satisfies_a_check() {
        assert!(!crate::tool::matched("no matches", "matches"));
        assert!(crate::tool::matched("a.rs:1: two matches here", "matches"));
    }

    #[test]
    fn search_skips_what_the_project_ignores_unless_you_name_it() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        for directory in ["vendor/dep", "src/out", "docs"] {
            fs::create_dir_all(root.join(directory))?;
        }
        fs::write(
            root.join(".gitignore"),
            "# build\nvendor/**\n*.log\n!keep.log\n/notes.txt\n",
        )?;
        fs::write(root.join("src/.gitignore"), "out/**\n")?;
        for file in [
            "vendor/dep/a.rs",
            "trace.log",
            "keep.log",
            "notes.txt",
            "docs/notes.txt",
            "src/out/b.rs",
            "src/c.rs",
        ] {
            fs::write(root.join(file), "needle")?;
        }
        let sandbox = Sandbox::new(root, temp.path().join("data"));
        let found = sandbox.search("needle", ".")?;
        let mut files: Vec<&str> = found.lines().filter_map(|l| l.split(':').next()).collect();
        files.sort_unstable();
        assert_eq!(files, ["docs/notes.txt", "keep.log", "src/c.rs"], "{found}");
        assert!(
            sandbox
                .search("needle", "vendor")?
                .contains("vendor/dep/a.rs")
        );
        let hidden = sandbox.search("no such text", ".")?;
        assert!(hidden.contains("were not searched"), "{hidden}");
        Ok(())
    }

    #[test]
    fn a_lowercase_search_finds_any_case_and_capitals_stay_exact() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir(&root)?;
        fs::write(root.join("a.py"), "TIMEOUT_SECONDS = 7\nÜber = 1\n")?;
        let sandbox = Sandbox::new(root, temp.path().join("data"));
        assert!(sandbox.search("timeout", ".")?.contains("a.py:1:"));
        assert!(sandbox.search("über", ".")?.contains("a.py:2:"));
        assert!(sandbox.search("TIMEOUT", ".")?.contains("a.py:1:"));
        assert_eq!(sandbox.search("Timeout", ".")?, "no matches");
        Ok(())
    }

    #[test]
    fn search_covers_thousands_of_files_and_keeps_one_order() -> TestResult {
        let temp = tempfile::tempdir()?;
        for folder in 0..70 {
            let directory = temp.path().join(format!("d{folder:02}"));
            fs::create_dir(&directory)?;
            for file in 0..100 {
                let text = match (folder, file) {
                    (0, 99) => "only here",
                    _ if file % 50 == 0 => "a marker here",
                    _ => "nothing",
                };
                fs::write(directory.join(format!("f{file:02}")), text)?;
            }
        }
        let sandbox = Sandbox::new(temp.path().to_path_buf(), temp.path().join("data"));
        let first = sandbox.search("marker", ".")?;
        assert_eq!(first.lines().count(), MAX_MATCHES + 1, "{first}");
        for _ in 0..5 {
            assert_eq!(sandbox.search("marker", ".")?, first);
        }
        assert_eq!(sandbox.search("only here", ".")?, "d00/f99:1: only here");
        Ok(())
    }

    #[test]
    fn a_value_from_a_hidden_settings_file_is_masked_wherever_it_shows_up() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir_all(root.join("service"))?;
        fs::write(
            root.join("service/.env"),
            "HANDLE=\"zq9-internal-handle-77\"\nMODE=production\nPORT=8080\n",
        )?;
        let text = "let a = \"zq9-internal-handle-77\";\n// production, port 8080\n";
        fs::write(root.join("app.rs"), text)?;
        let sandbox = Sandbox::new(root, temp.path().join("data"));
        let whole = sandbox.read("app.rs", None, None, None, 4096)?;
        assert!(!whole.contains("internal-handle"), "{whole}");
        assert!(whole.contains("production, port 8080"), "{whole}");
        let part = sandbox.read("app.rs", None, None, Some(14), 4096)?;
        assert!(!part.contains("handle-77"), "{part}");
        assert_eq!(sandbox.search("zq9-", "app.rs")?, "no matches");
        assert!(sandbox.search("let a", "app.rs")?.contains("****"));
        Ok(())
    }

    #[test]
    fn no_read_or_search_returns_a_credential_from_any_position() -> TestResult {
        let temp = tempfile::tempdir()?;
        let key = "AKIAIOSFODNN7ABCDEFG";
        let body = "MIIEowIBAAKCAQEAu1SU1LfVLPHCozMxH2Mo\n".repeat(4);
        let text = format!(
            "setting\nid = {key}\n-----BEGIN RSA PRIVATE KEY-----\n{body}-----END RSA PRIVATE KEY-----\nend\n"
        );
        fs::write(temp.path().join("config.txt"), &text)?;
        let sandbox = Sandbox::new(temp.path().to_path_buf(), temp.path().join("data"));
        let whole = sandbox.read("config.txt", None, None, None, 4096)?;
        assert!(whole.starts_with(mask::NOTE) && !whole.contains(&key[4..]));
        assert!(!whole.contains("MIIEow") && whole.ends_with("end\n"));
        let at = text.find(key).ok_or("no key")? + 6;
        let middle = sandbox.read("config.txt", None, None, Some(at as u64), 4096)?;
        assert!(!middle.contains(&key[8..]), "{middle}");
        let inside = text.find("AAKCAQ").ok_or("no body")?;
        let tail = sandbox.read("config.txt", None, None, Some(inside as u64), 4096)?;
        assert!(!tail.contains("AAKCAQ"), "{tail}");
        for guess in [&key[..6], "AAKCAQ"] {
            assert_eq!(sandbox.search(guess, "config.txt")?, "no matches");
        }
        let lead = 64 * 1024 - 19;
        let long = format!("{}\"{key}\"{}", "x".repeat(lead - 1), "y".repeat(100));
        fs::write(temp.path().join("min.js"), long)?;
        let split = sandbox.search(&key[..4], "min.js")?;
        assert_eq!(split, "no matches");
        let around = sandbox.search("xxxx", "min.js")?;
        assert!(!around.contains(&key[..8]), "{around}");
        let line = sandbox.search("id =", "config.txt")?;
        assert!(line.contains("id = ****"), "{line}");
        Ok(())
    }

    #[test]
    fn reads_inside_and_refuses_every_escape() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir_all(root.join("sub"))?;
        fs::create_dir_all(root.join("data"))?;
        fs::write(temp.path().join("outside.txt"), "secret outside")?;
        fs::write(root.join("sub/a.txt"), "one\ntwo needle\nthree")?;
        fs::write(root.join(".env"), "KEY=needle")?;
        fs::write(root.join("server.pem"), "needle")?;
        fs::write(root.join("data/ren.db"), "needle")?;
        symlink(temp.path().join("outside.txt"), root.join("link"))?;
        symlink(temp.path(), root.join("linkdir"))?;
        symlink(".env", root.join("visible"))?;
        let sandbox = Sandbox::new(root.clone(), root.join("data"));

        assert_eq!(
            sandbox.read("sub/a.txt", Some(2), Some(1), None, 4096)?,
            "two needle"
        );
        let absolute = root.join("sub/a.txt");
        assert!(
            sandbox
                .read(&absolute.to_string_lossy(), None, None, None, 4096)
                .is_ok()
        );
        for path in [
            "../outside.txt",
            "sub/../../outside.txt",
            "/etc/passwd",
            "link",
            "linkdir/outside.txt",
            "visible",
            ".env",
            "server.pem",
            "data/ren.db",
            "sub",
        ] {
            assert!(
                sandbox.read(path, None, None, None, 4096).is_err(),
                "{path}"
            );
        }
        assert_eq!(sandbox.list(".")?, "sub/");
        assert_eq!(sandbox.search("needle", ".")?, "sub/a.txt:2: two needle");
        assert_eq!(
            sandbox.search("needle", "sub/a.txt")?,
            "sub/a.txt:2: two needle"
        );
        Ok(())
    }

    #[test]
    fn a_path_wrong_only_in_capitals_is_found_and_reported() -> TestResult {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir_all(root.join("Docs"))?;
        fs::create_dir_all(root.join("data"))?;
        fs::write(root.join("Docs/README.md"), "one\ntwo")?;
        fs::write(root.join("twin.txt"), "lower")?;
        fs::write(root.join("TWIN.txt"), "upper")?;
        fs::write(root.join("data/ren.db"), "x")?;
        fs::write(root.join("Credentials.txt"), "x")?;
        fs::write(temp.path().join("outside.txt"), "x")?;
        symlink(temp.path().join("outside.txt"), root.join("Link"))?;
        let sandbox = Sandbox::new(root.clone(), root.join("data"));

        let read = sandbox.read("docs/readme.md", Some(2), None, None, 4096)?;
        assert_eq!(read, "[no `docs/readme.md`; this is `Docs/README.md`]\ntwo");
        assert!(sandbox.list("docs")?.ends_with("README.md"));
        assert_eq!(sandbox.search("two", "DOCS")?, "Docs/README.md:2: two");
        // An exact name wins, and two candidates are named instead of guessed between.
        assert_eq!(sandbox.read("twin.txt", None, None, None, 4096)?, "lower");
        let unsure = sandbox
            .read("Twin.txt", None, None, None, 4096)
            .err()
            .unwrap_or_default();
        assert!(unsure.contains("TWIN.txt, twin.txt"), "{unsure}");
        // Looking again never reaches what could not be read directly.
        for path in ["link", "credentials.TXT", "DATA/ren.db", "missing.md"] {
            assert!(
                sandbox.read(path, None, None, None, 4096).is_err(),
                "{path}"
            );
        }
        Ok(())
    }

    #[test]
    fn references_are_paths_with_optional_lines() {
        let found = references("see @src/a.rs#3-9, @b.md and @sky or mail a@b.com @x#2.");
        let labels: Vec<String> = found.iter().map(Reference::label).collect();
        assert_eq!(labels, ["src/a.rs lines 3-9", "b.md", "x line 2"]);
    }

    #[test]
    fn a_large_file_and_a_long_line_are_read_in_bounded_pieces() -> TestResult {
        let temp = tempfile::tempdir()?;
        let sandbox = Sandbox::new(temp.path().to_owned(), temp.path().join("data"));
        let mut big: String = (1..=200_000).map(|n| format!("row {n}\n")).collect();
        big.push_str(&"é".repeat(2_000_000));
        big.push_str("needle-in-a-long-line");
        big.push_str(&"x".repeat(100_000));
        big.push_str("\nlast\n");
        std::fs::write(temp.path().join("big.log"), &big)?;

        let head = sandbox.read("big.log", None, None, None, 4096)?;
        assert!(head.len() <= 4096, "{}", head.len());
        assert!(
            head.contains("row 1\n") && head.contains("continues"),
            "{head}"
        );
        let ranged = sandbox.read("big.log", Some(150_000), Some(2), None, 4096)?;
        assert!(
            ranged.contains("lines 150000-150001") && ranged.ends_with("row 150000\nrow 150001\n"),
            "{ranged}"
        );

        let found = sandbox.search("needle-in-a-long-line", "big.log")?;
        assert!(found.len() < 600, "{}", found.len());
        assert!(found.contains("big.log:200001 (byte "), "{found}");
        let at: u64 = found
            .split("(byte ")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .ok_or("no byte")?
            .parse()?;
        let around = sandbox.read("big.log", None, None, Some(at), 4096)?;
        assert!(around.contains("needle-in-a-long-line"), "{around}");
        let odd = sandbox.read("big.log", None, None, Some(at - 1), 4096)?;
        assert!(!odd.contains('\u{fffd}'), "{odd}");

        std::fs::write(
            temp.path().join("blob"),
            [vec![b'a'; 3_000_000], vec![0]].concat(),
        )?;
        std::fs::write(
            temp.path().join("early"),
            [vec![0], vec![b'a'; 3_000_000]].concat(),
        )?;
        assert!(sandbox.read("early", None, None, None, 4096).is_err());
        assert!(
            sandbox
                .read("blob", None, None, Some(2_999_000), 4096)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn a_missing_project_folder_has_nothing_to_watch() -> TestResult {
        let temp = tempfile::tempdir()?;
        let gone = Sandbox::new(temp.path().join("gone"), temp.path().join("data"));
        for path in [".", "a/b.txt"] {
            assert_eq!(
                gone.folders("search_files", path, 8),
                (Vec::new(), false),
                "{path}"
            );
        }
        Ok(())
    }

    #[test]
    fn a_project_folder_swapped_for_a_link_is_not_followed() -> TestResult {
        let temp = tempfile::tempdir()?;
        let (root, other) = (temp.path().join("work"), temp.path().join("other"));
        for folder in [&root, &other] {
            fs::create_dir(folder)?;
            fs::write(folder.join("a.txt"), "plain\n")?;
        }
        let sandbox = Sandbox::new(root.clone(), temp.path().join("data"));
        assert!(sandbox.read("a.txt", None, None, None, 4096).is_ok());
        fs::remove_dir_all(&root)?;
        std::os::unix::fs::symlink(&other, &root)?;
        assert!(sandbox.read("a.txt", None, None, None, 4096).is_err());
        assert!(sandbox.list(".").is_err());
        Ok(())
    }

    #[test]
    fn a_search_names_the_files_it_could_not_look_in() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        fs::create_dir(&root)?;
        let sandbox = Sandbox::new(root, temp.path().join("data"));
        fs::write(sandbox.root.join("data.bin"), b"\0\x01owner")?;
        let closed = sandbox.root.join("closed.txt");
        fs::write(&closed, "owner = ann\n")?;
        fs::set_permissions(&closed, fs::Permissions::from_mode(0o000))?;
        fs::create_dir(sandbox.root.join("dist"))?;
        fs::write(sandbox.root.join("dist/app.js"), "owner\n")?;
        let found = sandbox.search("owner", ".")?;
        for name in ["no matches", "data.bin", "dist"] {
            assert!(found.contains(name), "{found}");
        }
        if fs::read(&closed).is_err() {
            assert!(found.contains("closed.txt"), "{found}");
        }
        fs::write(sandbox.root.join("open.txt"), "owner = bob\n")?;
        let found = sandbox.search("owner", ".")?;
        assert!(!found.contains("data.bin"), "{found}");
        Ok(())
    }

    #[test]
    fn settings_files_named_for_secrets_are_not_read_or_listed() -> TestResult {
        for name in [
            "Prod.ENV",
            "staging.env",
            "env.production",
            "env.local",
            "secrets.yaml",
            "secrets.prod.json",
            "client_secret.json",
            "service.jks",
            "vault.kdbx",
            "prod.pfx",
        ] {
            assert!(forbidden(name), "{name}");
        }
        for name in [
            "Prod.ENV",
            "env.production",
            "secrets.yaml",
            "client_secret.json",
        ] {
            assert!(known::holds_secrets(name), "{name}");
        }
        for name in [
            "environment.md",
            "env.rs",
            "env.example",
            "secret.rs",
            "secrets.md",
            "secret_test.py",
            "keys.ts",
            "environment.yml",
        ] {
            assert!(!forbidden(name), "{name}");
        }
        Ok(())
    }

    #[test]
    fn a_granted_folder_is_reached_by_its_path_and_never_left() -> TestResult {
        let temp = tempfile::Builder::new().prefix("shared").tempdir()?;
        let base = temp.path().canonicalize()?;
        let (project, notes) = (base.join("project"), base.join("notes"));
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&notes)?;
        std::fs::write(notes.join("a.txt"), "plain")?;
        std::fs::write(base.join("secret.txt"), "outside")?;
        std::os::unix::fs::symlink(&notes, base.join("shortcut"))?;
        std::os::unix::fs::symlink(base.join("secret.txt"), notes.join("out.txt"))?;
        let plain = Sandbox::new(project, base.join("data"));
        let granted = plain.allowing(Allowed {
            folders: vec![notes.clone()],
            once: Vec::new(),
        });
        let path = |tail: &str| format!("{}/{tail}", base.display());

        assert!(plain.mounted("read_file", &path("notes/a.txt")).is_none());
        let Some((_, rest, inner)) = granted.mounted("read_file", &path("shortcut/a.txt")) else {
            return Err("a link to the folder should reach it".into());
        };
        assert_eq!(
            (
                rest.as_str(),
                inner.read(&rest, None, None, None, 4096)?.contains("plain")
            ),
            ("a.txt", true)
        );
        assert!(granted.mounted("read_file", &path("secret.txt")).is_none());
        assert!(
            granted
                .mounted("read_file", &path("notes/out.txt"))
                .is_none()
        );
        assert!(
            granted
                .mounted("read_file", &path("notes/../secret.txt"))
                .is_none()
        );
        assert!(!granted.reaches("read_file", &path("secret.txt")));
        assert!(granted.reaches("read_file", "../notes/a.txt"));
        assert!(granted.mounted("read_file", "../notes/a.txt").is_some());
        assert!(granted.mounted("read_file", "../secret.txt").is_none());
        let asked = outside(&base.join("project"), r#"{"path":"../notes"}"#);
        assert_eq!(
            asked.map(|place| place.folder),
            notes.to_str().map(str::to_owned)
        );
        std::fs::rename(&notes, base.join("moved"))?;
        assert!(!granted.reaches("read_file", &path("notes/a.txt")));
        Ok(())
    }
}

#[cfg(test)]
mod scale {
    use super::*;

    #[test]
    #[ignore = "needs REN_SEARCH_ROOT"]
    fn search_a_large_workspace() -> Result<(), String> {
        let Some(root) = std::env::var_os("REN_SEARCH_ROOT") else {
            return Err("set REN_SEARCH_ROOT".to_owned());
        };
        let sandbox = Sandbox::new(PathBuf::from(root), PathBuf::from("/nonexistent"));
        for query in [
            "the_needle_is_here",
            "absent_word_entirely",
            "config server",
        ] {
            let started = Instant::now();
            let found = sandbox.search(query, ".")?;
            let searched = started.elapsed();
            let started = Instant::now();
            let hits = sandbox.find(query, true).len();
            println!(
                "{query:<22} search_files {searched:>9.2?} {:>3} lines | ctrl+k {:>9.2?} {hits} hits | {}",
                found.lines().count(),
                started.elapsed(),
                found
                    .lines()
                    .last()
                    .unwrap_or_default()
                    .chars()
                    .take(70)
                    .collect::<String>()
            );
        }
        Ok(())
    }
}
