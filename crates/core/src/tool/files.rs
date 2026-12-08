//! Read-only file access confined to the workspace root.
//!
//! Paths are opened with `openat2(RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS)`, so the kernel itself
//! refuses escapes without a check-then-open race. Hidden and credential-like names are refused.

use rustix::fs::{CWD, Dir, FileType, Mode, OFlags, ResolveFlags, openat, openat2};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

const MAX_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ENTRIES: usize = 500;
const MAX_MATCHES: usize = 100;
const MAX_VISITED: usize = 5000;
const MAX_DEPTH: usize = 12;
const SEARCH_TIME: Duration = Duration::from_secs(8);
const MISSING: &str = "no such file or directory";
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

    pub(super) fn search(&self, query: &str, path: &str) -> Result<String, String> {
        if query.is_empty() {
            return Err("query must not be empty".to_owned());
        }
        let started = Instant::now();
        let mut pending = vec![(self.locate(path)?.0, 0)];
        let mut matches = Vec::new();
        let mut visited = 0;
        let mut complete = true;
        while let Some((directory, depth)) = pending.pop() {
            for (name, is_directory) in self.entries(&directory)? {
                visited += 1;
                if visited > MAX_VISITED
                    || matches.len() >= MAX_MATCHES
                    || started.elapsed() > SEARCH_TIME
                {
                    complete = false;
                    pending.clear();
                    break;
                }
                let child = if directory == Path::new(".") {
                    PathBuf::from(&name)
                } else {
                    directory.join(&name)
                };
                if is_directory {
                    // Build output would drown real results.
                    if depth < MAX_DEPTH && name != "target" && name != "node_modules" {
                        pending.push((child, depth + 1));
                    }
                    continue;
                }
                let Ok(text) = self.open(&child).and_then(Self::text) else {
                    continue;
                };
                for (number, line) in text.lines().enumerate() {
                    if line.contains(query) && matches.len() < MAX_MATCHES {
                        let line: String = line.trim().chars().take(200).collect();
                        matches.push(format!("{}:{}: {line}", child.display(), number + 1));
                    }
                }
            }
        }
        if matches.is_empty() {
            matches.push("no matches".to_owned());
        }
        if !complete {
            matches.push("[search stopped at its limit; narrow the path]".to_owned());
        }
        Ok(matches.join("\n"))
    }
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
}
