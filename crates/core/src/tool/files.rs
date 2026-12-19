//! Read-only file access confined to the workspace root.
//!
//! Paths are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, so the kernel itself
//! refuses escapes without a check-then-open race. Hidden and credential-like names are refused.

use protocol::FileHit;
use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, ResolveFlags, openat, openat2};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;
const MAX_MATCHES: usize = 100;
const MAX_VISITED: usize = 5000;
const MAX_DEPTH: usize = 12;
const MAX_HITS: usize = 30;
const MAX_REFERENCES: usize = 5;
const GENERATED: [&str; 6] = [
    "target",
    "node_modules",
    "dist",
    "build",
    "__pycache__",
    "venv",
];
const SEARCH_TIME: Duration = Duration::from_secs(8);
pub(crate) const MISSING: &str = "no such file or directory";
const SECRET_SUFFIXES: [&str; 5] = [".pem", ".key", ".p12", ".pfx", ".keystore"];
const SECRET_PREFIXES: [&str; 4] = ["id_rsa", "id_ed25519", "id_ecdsa", "credentials"];

fn forbidden(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with('.')
        || SECRET_SUFFIXES.iter().any(|s| lower.ends_with(s))
        || SECRET_PREFIXES.iter().any(|p| lower.starts_with(p))
}

/// Says which file was opened, when it is not the one named.
fn noted(note: Option<String>, text: String) -> String {
    match note {
        Some(note) => format!("{note}\n{text}"),
        None => text,
    }
}

#[derive(Clone, Debug)]
pub struct Sandbox {
    root: PathBuf,
    /// Ren's own data, which is never readable even if it lies inside the root.
    excluded: PathBuf,
}

impl Sandbox {
    pub fn new(root: PathBuf, excluded: PathBuf) -> Self {
        Self { root, excluded }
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
        let requested = Path::new(path);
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
        let root = openat(
            CWD,
            &self.root,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| format!("cannot open the workspace: {error}"))?;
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
    ) -> Result<String, String> {
        let (found, note) = self.locate(path)?;
        let mut text = Self::text(self.open(&found)?)?;
        if offset.is_some() || limit.is_some() {
            text = text
                .lines()
                .skip(offset.unwrap_or(1).saturating_sub(1))
                .take(limit.unwrap_or(usize::MAX))
                .collect::<Vec<_>>()
                .join("\n");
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

    fn walk(&self, start: PathBuf, mut visit: impl FnMut(&Path) -> bool) -> Result<bool, String> {
        let started = Instant::now();
        let mut pending = vec![(start, 0)];
        let mut visited = 0;
        while let Some((directory, depth)) = pending.pop() {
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
                if is_directory {
                    if depth < MAX_DEPTH && !GENERATED.contains(&name.as_str()) {
                        pending.push((child, depth + 1));
                    }
                } else if !visit(&child) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn lines(&self, path: &Path, mut found: impl FnMut(usize, &str) -> bool) {
        let Ok(text) = self.open(path).and_then(Self::text) else {
            return;
        };
        for (number, line) in text.lines().enumerate() {
            if !found(number + 1, line) {
                break;
            }
        }
    }

    pub(super) fn search(&self, query: &str, path: &str) -> Result<String, String> {
        if query.is_empty() {
            return Err("query must not be empty".to_owned());
        }
        let mut matches = Vec::new();
        let (found, _) = self.locate(path)?;
        let mut visit = |child: &Path| {
            self.lines(child, |number, line| {
                if line.contains(query) && matches.len() < MAX_MATCHES {
                    let line: String = line.trim().chars().take(200).collect();
                    matches.push(format!("{}:{number}: {line}", child.display()));
                }
                matches.len() < MAX_MATCHES
            });
            matches.len() < MAX_MATCHES
        };
        let file = self.open(&found)?;
        let complete = if file.metadata().is_ok_and(|m| m.is_file()) {
            Self::text(file)?;
            visit(&found)
        } else {
            self.walk(found.clone(), visit)?
        };
        if matches.is_empty() {
            matches.push("no matches".to_owned());
        }
        if !complete {
            matches.push("[search stopped at its limit; narrow the path]".to_owned());
        }
        Ok(matches.join("\n"))
    }

    pub fn find(&self, query: &str, contents: bool) -> Vec<FileHit> {
        let query = query.trim().to_lowercase();
        let mut named = Vec::new();
        let mut inside = Vec::new();
        let walked = self.walk(PathBuf::from("."), |child| {
            let path = child.display().to_string();
            let lower = path.to_lowercase();
            if query.split_whitespace().all(|word| lower.contains(word)) {
                named.push(path.clone());
            }
            if contents && query.chars().count() >= 3 && inside.len() < MAX_HITS {
                self.lines(child, |number, line| {
                    let hit = line.to_lowercase().contains(&query);
                    if hit {
                        inside.push(FileHit {
                            path: path.clone(),
                            line: u32::try_from(number).ok(),
                            excerpt: line.trim().chars().take(120).collect(),
                        });
                    }
                    !hit
                });
            }
            true
        });
        if walked.is_err() {
            return Vec::new();
        }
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
        let text = Self::text(self.open(&found)?)?;
        let skip = reference.from.map_or(0, |from| from.saturating_sub(1)) as usize;
        let take = match (reference.from, reference.to) {
            (Some(from), Some(to)) => to.saturating_sub(from) as usize + 1,
            _ => usize::MAX,
        };
        let (mut bytes, mut lines) = (0, 0);
        for line in text.lines().skip(skip).take(take) {
            bytes += line.len() as u64 + 1;
            lines += 1;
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
        if found.len() == MAX_REFERENCES {
            break;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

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

        assert_eq!(sandbox.read("sub/a.txt", Some(2), Some(1))?, "two needle");
        let absolute = root.join("sub/a.txt");
        assert!(
            sandbox
                .read(&absolute.to_string_lossy(), None, None)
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
            assert!(sandbox.read(path, None, None).is_err(), "{path}");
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

        let read = sandbox.read("docs/readme.md", Some(2), None)?;
        assert_eq!(read, "[no `docs/readme.md`; this is `Docs/README.md`]\ntwo");
        assert!(sandbox.list("docs")?.ends_with("README.md"));
        assert_eq!(sandbox.search("two", "DOCS")?, "Docs/README.md:2: two");
        // An exact name wins, and two candidates are named instead of guessed between.
        assert_eq!(sandbox.read("twin.txt", None, None)?, "lower");
        let unsure = sandbox
            .read("Twin.txt", None, None)
            .err()
            .unwrap_or_default();
        assert!(unsure.contains("TWIN.txt, twin.txt"), "{unsure}");
        // Looking again never reaches what could not be read directly.
        for path in ["link", "credentials.TXT", "DATA/ren.db", "missing.md"] {
            assert!(sandbox.read(path, None, None).is_err(), "{path}");
        }
        Ok(())
    }

    #[test]
    fn references_are_paths_with_optional_lines() {
        let found = references("see @src/a.rs#3-9, @b.md and @sky or mail a@b.com @x#2.");
        let labels: Vec<String> = found.iter().map(Reference::label).collect();
        assert_eq!(labels, ["src/a.rs lines 3-9", "b.md", "x line 2"]);
    }
}
