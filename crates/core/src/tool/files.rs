//! Read-only file access confined to the workspace root.
//!
//! Paths are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, so the kernel itself
//! refuses escapes without a check-then-open race. Hidden and credential-like names are refused.

mod mask;
mod stream;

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
const WINDOW: usize = 32 * 1024;
const HEADER_ROOM: usize = 256;
const SHOWN: usize = 200;
const LEAD: usize = 60;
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
            let text = stream::window(&file, from, limit.unwrap_or(usize::MAX), room)?;
            let after = file.metadata().map_err(|e| e.to_string())?;
            if (after.len(), after.mtime(), after.mtime_nsec())
                != (before.len(), before.mtime(), before.mtime_nsec())
            {
                return Err("the file changed while it was read; read it again".to_owned());
            }
            return Ok(noted(note, text));
        }
        let mut bytes = Self::text(file)?.into_bytes();
        let masked = mask::Masker::default().mask(&mut bytes);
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

    fn matching(
        &self,
        path: &Path,
        query: &str,
        fold: bool,
        deadline: Instant,
        mut found: impl FnMut(usize, u64, String) -> bool,
    ) -> Result<(), String> {
        let file = self.open(path)?;
        if !file.metadata().is_ok_and(|m| m.is_file()) {
            return Err("not a regular file".to_owned());
        }
        let mut carried: Vec<u8> = Vec::new();
        let mut matched = 0;
        let mut masker = mask::Masker::default();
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
                masker.mask(shown.to_mut());
            } else {
                masker.pass(&carried);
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
        Ok(())
    }

    pub(super) fn search(&self, query: &str, path: &str) -> Result<String, String> {
        if query.is_empty() {
            return Err("query must not be empty".to_owned());
        }
        let mut matches = Vec::new();
        let (found, _) = self.locate(path)?;
        let deadline = Instant::now() + SEARCH_TIME;
        let mut visit = |child: &Path| -> Result<bool, String> {
            self.matching(child, query, false, deadline, |number, at, line| {
                let place = if line.len() >= SHOWN {
                    format!("{number} (byte {at})")
                } else {
                    number.to_string()
                };
                if matches.len() < MAX_MATCHES {
                    matches.push(format!("{}:{place}: {line}", child.display()));
                }
                matches.len() < MAX_MATCHES
            })?;
            Ok(matches.len() < MAX_MATCHES && Instant::now() < deadline)
        };
        let file = self.open(&found)?;
        let complete = if file.metadata().is_ok_and(|m| m.is_file()) {
            visit(&found)?
        } else {
            self.walk(found.clone(), |child| visit(child).unwrap_or(true))?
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
        let deadline = Instant::now() + SEARCH_TIME;
        let walked = self.walk(PathBuf::from("."), |child| {
            let path = child.display().to_string();
            let lower = path.to_lowercase();
            if query.split_whitespace().all(|word| lower.contains(word)) {
                named.push(path.clone());
            }
            if contents && query.chars().count() >= 3 && inside.len() < MAX_HITS {
                let _ = self.matching(child, &query, true, deadline, |number, _, line| {
                    inside.push(FileHit {
                        path: path.clone(),
                        line: u32::try_from(number).ok(),
                        excerpt: line.chars().take(120).collect(),
                    });
                    false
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
}
