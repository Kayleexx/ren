//! File access confined to the workspace root.
//!
//! Paths are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, so the kernel itself
//! refuses escapes without a check-then-open race. Hidden and credential-like names are refused.

mod edit;
mod ignore;
mod known;
mod layer;
pub(crate) use known::holds_secrets;
mod mask;
mod references;
mod stream;

pub(crate) use edit::{CHANGED, CHANGED_SINCE, OPEN, Standing, Taken, Took, digest, temporary};
pub use edit::{Change, Staged};
pub(crate) use layer::{Layer, Overrides};
pub use mask::holds_key;
pub(crate) use mask::{NOTE as MASKED, hidden};
use protocol::FileHit;
pub use references::{Reference, references};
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
pub(crate) const GENERATED: [&str; 6] = [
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
const PATTERN_BYTES: usize = 1 << 20;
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

fn patterned(query: &str) -> bool {
    query.contains([
        '.', '^', '$', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\',
    ])
}

fn pattern(query: &str, fold: bool) -> Option<Regex> {
    let either = format!("{}|(?:{query})", regex::escape(query));
    let build = |unicode: bool| {
        RegexBuilder::new(&either)
            .unicode(unicode)
            .case_insensitive(fold)
            .multi_line(true)
            .crlf(true)
            .size_limit(PATTERN_BYTES)
            .build()
            .ok()
    };
    build(true).or_else(|| build(false))
}

struct Sought<'a> {
    query: &'a str,
    fold: bool,
    skim: Option<Regex>,
    pattern: Option<Regex>,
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
    layer: Layer,
}

impl Sandbox {
    pub(crate) fn data_dir(&self) -> &Path {
        &self.excluded
    }

    pub fn new(root: PathBuf, excluded: PathBuf) -> Self {
        Self {
            root,
            excluded,
            allowed: Arc::default(),
            known: Arc::default(),
            layer: Layer::default(),
        }
    }

    pub(crate) fn layer(&self) -> &Layer {
        &self.layer
    }

    pub(crate) fn current_bytes(&self, path: &str) -> Option<Vec<u8>> {
        match self.layer.get(Path::new(path)) {
            Some(held) => held.map(|bytes| bytes.to_vec()),
            None => std::fs::read(self.root.join(path)).ok(),
        }
    }

    pub(crate) fn layered(self, files: Overrides) -> Self {
        for (path, content) in files {
            self.layer.put(&path, content);
        }
        self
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
        match self.layer.get(relative) {
            Some(Some(content)) => return Layer::open(&content),
            Some(None) => return Err(MISSING.to_owned()),
            None => {}
        }
        self.open_disk(relative)
    }

    fn open_disk(&self, relative: &Path) -> Result<File, String> {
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
            rustix::io::Errno::NOENT => format!(
                "the project folder is gone: {} was deleted or moved",
                self.root.display()
            ),
            other => format!("cannot open the project folder: {other}"),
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
        let drafted = || {
            self.layer
                .under(&requested)
                .iter()
                .any(|(_, _, present)| *present)
        };
        match self.open(&requested) {
            Err(error) if error == MISSING && !drafted() => {}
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
        let held = self.layer.under(relative);
        let found = match self.open(relative) {
            Ok(directory) => self.listed(relative, &directory)?,
            Err(error) if error == MISSING && held.iter().any(|(_, _, present)| *present) => {
                Vec::new()
            }
            Err(error) => return Err(error),
        };
        let mut entries: BTreeMap<String, bool> = found.into_iter().collect();
        for (name, deeper, present) in held {
            if present {
                entries.entry(name).or_insert(deeper);
            } else if !deeper {
                entries.remove(&name);
            }
        }
        Ok(entries.into_iter().collect())
    }

    fn listed(&self, relative: &Path, directory: &File) -> Result<Vec<(String, bool)>, String> {
        let mut entries = Vec::new();
        for entry in Dir::read_from(directory).map_err(|_| "not a directory".to_owned())? {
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
        sought: &Sought<'_>,
        deadline: Instant,
        mut found: impl FnMut(usize, u64, String) -> bool,
    ) -> Result<(), String> {
        let query = sought.query;
        let mut file = self.open(path)?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_owned());
        }
        if let Some(skim) = sought
            .skim
            .as_ref()
            .filter(|_| metadata.len() <= SKIMMED_WHOLE)
        {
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
                let literal = if sought.fold {
                    text.to_lowercase().find(query)
                } else {
                    text.find(query)
                };
                let line = text.trim_end_matches(['\n', '\r']);
                let shaped = sought
                    .pattern
                    .as_ref()
                    .and_then(|pattern| pattern.find(line.as_bytes()));
                literal.into_iter().chain(shaped.map(|m| m.start())).min()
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
        let shaped = pattern(query, fold).filter(|_| patterned(query));
        let sought = Sought {
            query,
            fold,
            skim: shaped.clone().or_else(|| skim(query, fold)),
            pattern: shaped,
        };
        let mut skipped = Skipped::default();
        let failed = Mutex::new(BTreeMap::new());
        let (files, listed) = if file.metadata().is_ok_and(|m| m.is_file()) {
            (vec![found], true)
        } else {
            self.files(found, Some(&mut skipped))?
        };
        let (mut matches, scanned) = Self::scan(&files, MAX_MATCHES, deadline, |child| {
            let mut here = Vec::new();
            let looked = self.matching(child, &sought, deadline, |number, at, line| {
                let place = if line.len() >= SHOWN {
                    format!("{number} (byte {at})")
                } else {
                    number.to_string()
                };
                here.push(format!("{}:{place}: {line}", child.display()));
                here.len() <= MAX_MATCHES
            });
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
        if sought.pattern.is_none() && patterned(query) {
            matches.push("[not a valid pattern, so it was searched as plain text]".to_owned());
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
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod scale;
