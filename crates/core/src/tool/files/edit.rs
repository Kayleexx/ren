use super::{MAX_DEPTH, MAX_FILE_BYTES, MISSING, Sandbox, ignore, mask};
use rustix::{
    fs::{
        AtFlags, CWD, Gid, Mode, OFlags, RenameFlags, ResolveFlags, fchmod, fchown, flistxattr,
        fsync, mkdirat, openat, openat2, renameat_with, unlinkat,
    },
    io::Errno,
};
use sha2::{Digest, Sha256};
use std::{
    fmt::Write as _,
    fs::File,
    io::{Read, Write as _},
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

const MAX_CHANGE: usize = 32 * 1024;
const MAX_SHOWN: usize = 64 * 1024;
const CONTEXT: usize = 3;
const MANY_LINES: usize = 200;
const SHORT_FILE: usize = 20;
const BUILD_FILES: [&str; 22] = [
    "makefile",
    "gnumakefile",
    "justfile",
    "rakefile",
    "gemfile",
    "procfile",
    "vagrantfile",
    "jenkinsfile",
    "cmakelists.txt",
    "build.rs",
    "setup.py",
    "conftest.py",
    "noxfile.py",
    "tasks.py",
    "go.mod",
    "go.sum",
    "gradlew",
    "codeowners",
    "requirements.txt",
    "constraints.txt",
    "package.swift",
    "build.zig",
];
const BUILD_STARTS: [&str; 5] = [
    "dockerfile",
    "containerfile",
    "docker-compose",
    "compose.",
    "requirements-",
];
const CONFIG_ENDINGS: [&str; 24] = [
    "toml",
    "yaml",
    "yml",
    "json",
    "jsonc",
    "json5",
    "ini",
    "cfg",
    "conf",
    "config",
    "properties",
    "env",
    "lock",
    "xml",
    "plist",
    "gradle",
    "kts",
    "tf",
    "tfvars",
    "nix",
    "service",
    "mk",
    "cmake",
    "csproj",
];
const SCRIPT_ENDINGS: [&str; 10] = [
    "sh", "bash", "zsh", "fish", "ps1", "psm1", "bat", "cmd", "command", "awk",
];
const RUN_FOLDERS: [&str; 7] = ["ci", "hooks", "scripts", "bin", "deploy", "infra", "tools"];
const INSTRUCTIONS: [&str; 5] = [
    "agents.md",
    "claude.md",
    "gemini.md",
    "skill.md",
    "copilot-instructions.md",
];

mod command;
mod remove;

pub(crate) use command::{Taken, Took};

static WRITING: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub from: Option<String>,
    pub at: u32,
    pub old: String,
    pub new: String,
    pub before: Option<String>,
    pub after: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Staged {
    pub change: Change,
    pub first: u32,
    pub diff: String,
    pub added: u32,
    pub removed: u32,
    pub risk: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Written {
    Done,
    Left(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Before,
    After,
    Changed,
    Unknown,
}

pub(crate) fn temporary(operation: &str) -> String {
    format!(".ren-{operation}")
}

pub(crate) fn digest(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

fn unseen(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        || (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
}

fn plain(text: &str) -> Result<(), String> {
    let returns = text.matches('\r').count();
    if text.chars().any(unseen) || returns != text.matches("\r\n").count() {
        return Err("the new text holds invisible control characters".to_owned());
    }
    Ok(())
}

fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn show(out: &mut String, mark: char, line: &str) {
    out.push(mark);
    out.push_str(line);
    if !line.ends_with('\n') {
        out.push_str("\n\\no newline at the end\n");
    }
}

struct Hunk {
    first: usize,
    diff: String,
    added: usize,
    removed: usize,
    from: usize,
    until: usize,
}

fn hunk(was: &str, at: usize, old: &str, new: &str) -> Hunk {
    let start = was[..at].rfind('\n').map_or(0, |end| end + 1);
    let ended = at + old.len();
    let end = if ended > start && was[..ended].ends_with('\n') && new.ends_with('\n') {
        ended
    } else {
        was[ended..]
            .find('\n')
            .map_or(was.len(), |end| ended + end + 1)
    };
    let becomes = format!("{}{new}{}", &was[start..at], &was[ended..end]);
    let (gone, come) = (lines(&was[start..end]), lines(&becomes));
    let head = gone.iter().zip(&come).take_while(|(a, b)| a == b).count();
    let tail = gone[head..]
        .iter()
        .rev()
        .zip(come[head..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let above = lines(&was[..start]);
    let below = lines(&was[end..]);
    let before: Vec<&str> = above.iter().chain(&gone[..head]).copied().collect();
    let after: Vec<&str> = gone[gone.len() - tail..]
        .iter()
        .chain(&below)
        .copied()
        .collect();
    let lead = &before[before.len().saturating_sub(CONTEXT)..];
    let trail = &after[..after.len().min(CONTEXT)];
    let (gone, come) = (
        &gone[head..gone.len() - tail],
        &come[head..come.len() - tail],
    );
    let mut diff = String::new();
    for line in lead {
        show(&mut diff, ' ', line);
    }
    for line in gone {
        show(&mut diff, '-', line);
    }
    for line in come {
        show(&mut diff, '+', line);
    }
    for line in trail {
        show(&mut diff, ' ', line);
    }
    let size = |lines: &[&str]| lines.iter().map(|line| line.len()).sum::<usize>();
    let from = size(&before) - size(lead);
    Hunk {
        first: before.len() - lead.len() + 1,
        diff,
        added: come.len(),
        removed: gone.len(),
        from,
        until: from + size(lead) + size(gone) + size(trail),
    }
}

impl Change {
    pub(crate) fn onto(&self, now: Option<&[u8]>) -> Result<Option<Vec<u8>>, String> {
        if now.map(digest) != self.before {
            return Err(match self.before {
                Some(_) => CHANGED.to_owned(),
                None => "a file with that name exists now; read it first".to_owned(),
            });
        }
        if self.after.is_empty() {
            return Ok(None);
        }
        self.forward(now)
            .filter(|bytes| digest(bytes) == self.after)
            .map(Some)
            .ok_or_else(|| "the stored change does not fit the file".to_owned())
    }

    fn forward(&self, was: Option<&[u8]>) -> Option<Vec<u8>> {
        let was = was.unwrap_or_default();
        self.splice(was, &self.old, &self.new)
    }

    pub(crate) fn undone(&self, now: &[u8]) -> Result<Option<Vec<u8>>, String> {
        let Some(before) = &self.before else {
            return Ok(None);
        };
        self.backward(now)
            .filter(|bytes| digest(bytes) == *before)
            .map(Some)
            .ok_or_else(|| "the stored change does not fit the file".to_owned())
    }

    fn backward(&self, now: &[u8]) -> Option<Vec<u8>> {
        self.splice(now, &self.new, &self.old)
    }

    fn splice(&self, text: &[u8], out: &str, into: &str) -> Option<Vec<u8>> {
        let at = self.at as usize;
        let end = at.checked_add(out.len())?;
        if text.get(at..end)? != out.as_bytes() {
            return None;
        }
        Some([&text[..at], into.as_bytes(), &text[end..]].concat())
    }
}

struct Place {
    parent: File,
    name: String,
}

struct Found {
    bytes: Vec<u8>,
    mode: u32,
    owner: (u32, u32),
}

impl Sandbox {
    fn target(&self, path: &str) -> Result<(PathBuf, String), String> {
        let relative = self.relative(path).map_err(|error| {
            error
                .replace("readable", "editable")
                .replace("hidden and", "hidden, `.git` and")
        })?;
        if relative == Path::new(".") {
            return Err("name a file, not the project folder".to_owned());
        }
        if self
            .root
            .components()
            .any(|part| part.as_os_str() == ".git")
        {
            return Err("this project is inside a `.git` folder, which is never edited".to_owned());
        }
        if relative.components().count() > MAX_DEPTH {
            return Err("the path has too many folders".to_owned());
        }
        let shown = relative
            .to_str()
            .filter(|shown| !shown.chars().any(|c| c.is_control() || unseen(c)))
            .ok_or("the path must be plain text")?
            .to_owned();
        Ok((relative, shown))
    }

    pub(crate) fn editable(&self, path: &str) -> Result<String, String> {
        self.target(path).map(|(_, shown)| shown)
    }

    pub(crate) fn names(&self, path: &str) -> Option<String> {
        let found = self.locate(path).map(|(found, _)| found);
        let found = found.or_else(|_| self.relative(path)).ok()?;
        found.to_str().map(str::to_owned)
    }

    fn folder(&self, relative: &Path) -> Result<File, Errno> {
        let root = openat2(
            CWD,
            &self.root,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )?;
        let relative = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        openat2(
            &root,
            relative,
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        )
        .map(File::from)
    }

    fn place(&self, path: &str, make: bool) -> Result<Place, String> {
        let (relative, _) = self.target(path)?;
        let name = relative
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("name a file")?
            .to_owned();
        let folder = relative.parent().unwrap_or(Path::new(""));
        if crate::watch::remote(&self.root.join(folder)) {
            return Err(NETWORK.to_owned());
        }
        let mut opened = self.folder(folder);
        if make && matches!(opened, Err(Errno::NOENT)) {
            let mut held = self.folder(Path::new("")).map_err(refused)?;
            let mut walked = PathBuf::new();
            for part in folder.components() {
                match mkdirat(&held, part.as_os_str(), Mode::from_raw_mode(0o777)) {
                    Ok(()) => fsync(&held).map_err(refused)?,
                    Err(Errno::EXIST) => {}
                    Err(error) => return Err(refused(error)),
                }
                walked.push(part);
                held = self.folder(&walked).map_err(refused)?;
            }
            opened = Ok(held);
        }
        let parent = opened.map_err(refused)?;
        Ok(Place { parent, name })
    }

    pub(crate) fn stage_edit(&self, path: &str, old: &str, new: &str) -> Result<Staged, String> {
        let (relative, shown) = self.target(path)?;
        if old.is_empty() {
            return Err("`old` must be the exact text to replace".to_owned());
        }
        if old.len().max(new.len()) > MAX_CHANGE {
            return Err("change at most 32 KB at a time".to_owned());
        }
        let found = self
            .current(&relative, path)?
            .ok_or_else(|| format!("{MISSING}; create_file makes a new one"))?;
        found.editable()?;
        let was = String::from_utf8(found.bytes)
            .ok()
            .filter(|text| !text.contains('\0'))
            .ok_or("only UTF-8 text files can be edited")?;
        let returns = was.matches("\r\n").count();
        let windows = returns > 0 && returns == was.matches('\n').count();
        let ends = |text: &str| match windows {
            true => text.replace("\r\n", "\n").replace('\n', "\r\n"),
            false => text.to_owned(),
        };
        let (old, new) = (ends(old), ends(new));
        plain(&new)?;
        if old == new {
            return Err("`old` and `new` are the same".to_owned());
        }
        let at = was
            .find(&old)
            .ok_or("`old` is not in the file; copy it exactly, without line numbers")?;
        let next = at + was[at..].chars().next().map_or(1, char::len_utf8);
        if was[next..].contains(&old) {
            return Err("`old` is in the file more than once; include more lines".to_owned());
        }
        let becomes = format!("{}{new}{}", &was[..at], &was[at + old.len()..]);
        if becomes.len() as u64 > MAX_FILE_BYTES {
            return Err("the file would be larger than 2 MiB".to_owned());
        }
        let change = Change {
            path: shown,
            from: None,
            at: at as u32,
            before: Some(digest(was.as_bytes())),
            after: digest(becomes.as_bytes()),
            old,
            new,
        };
        self.staged(&relative, change, &was, &becomes, found.mode)
    }

    fn current(&self, relative: &Path, path: &str) -> Result<Option<Found>, String> {
        let disk = match self.place(path, false) {
            Ok(place) => place.read(&place.name)?,
            Err(error) if self.layer.get(relative).is_none() => return Err(error),
            Err(_) => None,
        };
        Ok(match self.layer.get(relative) {
            Some(held) => held.map(|bytes| Found {
                bytes: bytes.to_vec(),
                mode: disk.as_ref().map_or(0o644, |found| found.mode),
                owner: disk.map_or((0, 0), |found| found.owner),
            }),
            None => disk,
        })
    }

    pub(crate) fn disk(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let (relative, _) = self.target(path)?;
        let folder = relative.parent().unwrap_or(Path::new(""));
        if matches!(self.folder(folder), Err(Errno::NOENT)) {
            return Ok(None);
        }
        let place = self.place(path, false)?;
        Ok(place.read(&place.name)?.map(|found| found.bytes))
    }

    pub(crate) fn stage_create(&self, path: &str, content: &str) -> Result<Staged, String> {
        let (relative, shown) = self.target(path)?;
        if content.len() > MAX_CHANGE {
            return Err("a new file can start with at most 32 KB; add the rest after".to_owned());
        }
        plain(content)?;
        self.free(&relative)?;
        let change = Change {
            path: shown,
            from: None,
            at: 0,
            old: String::new(),
            new: content.to_owned(),
            before: None,
            after: digest(content.as_bytes()),
        };
        self.staged(&relative, change, "", content, 0)
    }

    fn staged(
        &self,
        relative: &Path,
        change: Change,
        was: &str,
        becomes: &str,
        mode: u32,
    ) -> Result<Staged, String> {
        let at = change.at as usize;
        let hunk = hunk(was, at, &change.old, &change.new);
        if hunk.diff.len() > MAX_SHOWN {
            return Err("the changed lines are too long to show you in full".to_owned());
        }
        let hides = |text: &str, from: usize, until: usize| {
            let mut bytes = text.as_bytes().to_vec();
            mask::mask(&mut bytes, self.known());
            bytes[from..until] != text.as_bytes()[from..until]
        };
        if hides(was, hunk.from, hunk.until) {
            return Err("those lines hold a credential, which is never edited".to_owned());
        }
        let secret = hides(becomes, at, at + change.new.len());
        let risk = if secret {
            Some("the new text looks like it holds a secret".to_owned())
        } else {
            self.risk(relative, was, becomes, &hunk, mode)
        };
        Ok(Staged {
            change,
            first: hunk.first as u32,
            diff: hunk.diff,
            added: hunk.added as u32,
            removed: hunk.removed as u32,
            risk,
        })
    }

    fn risk(
        &self,
        relative: &Path,
        was: &str,
        becomes: &str,
        hunk: &Hunk,
        mode: u32,
    ) -> Option<String> {
        let name = relative.file_name()?.to_str()?.to_ascii_lowercase();
        let ending = name.rsplit_once('.').map_or("", |(_, ending)| ending);
        let folders: Vec<String> = relative
            .parent()?
            .components()
            .filter_map(|part| Some(part.as_os_str().to_str()?.to_ascii_lowercase()))
            .collect();
        let within = |names: &[&str]| {
            folders
                .iter()
                .any(|folder| names.contains(&folder.as_str()))
        };
        let total = was.lines().count();
        let reason = if BUILD_FILES.contains(&name.as_str())
            || BUILD_STARTS.iter().any(|start| name.starts_with(start))
        {
            "it is a build file"
        } else if name.contains("-lock.") || ending == "lock" {
            "it is a lock file"
        } else if SCRIPT_ENDINGS.contains(&ending)
            || mode & 0o111 != 0
            || was.starts_with("#!")
            || becomes.starts_with("#!")
        {
            "it is a script that can be run"
        } else if CONFIG_ENDINGS.contains(&ending) || name.contains(".config.") {
            "it is a settings file"
        } else if within(&RUN_FOLDERS) {
            "it is in a folder of scripts or automation"
        } else if within(&["migrations", "migration"]) {
            "it is a database migration"
        } else if INSTRUCTIONS.contains(&name.as_str()) || within(&["prompts", "skills"]) {
            "it holds instructions for agents"
        } else if crate::storage::separate_copy(&self.root, &self.root.join(relative)) {
            "it belongs to another project inside this one"
        } else if self.is_ignored(relative) {
            "git ignores it, so git cannot bring it back"
        } else if !was.trim().is_empty() && becomes.trim().is_empty() {
            "it empties the file"
        } else if hunk.added.max(hunk.removed) > MANY_LINES {
            "it changes more than 200 lines"
        } else if total > SHORT_FILE && hunk.removed.saturating_sub(hunk.added) * 2 > total {
            "it removes more than half of the file"
        } else {
            return None;
        };
        Some(reason.to_owned())
    }

    fn is_ignored(&self, relative: &Path) -> bool {
        let mut chain = ignore::Chain::new();
        self.rules_in(Path::new("."), &mut chain);
        let mut walked = PathBuf::new();
        let parts: Vec<_> = relative.components().collect();
        for (at, part) in parts.iter().enumerate() {
            walked.push(part);
            let folder = at + 1 < parts.len();
            if ignore::ignored(&chain, &walked, folder) {
                return true;
            }
            if folder {
                self.rules_in(&walked, &mut chain);
            }
        }
        false
    }

    pub(crate) fn revert(&self, change: &Change, temporary: &str) -> Result<(), String> {
        let (before, after) = (change.before.as_deref(), Some(&*change.after));
        let undone = self.undo(change, temporary);
        self.outcome(undone, &change.path, (after, before), temporary)
    }

    fn outcome(
        &self,
        done: Result<Written, String>,
        path: &str,
        (from, to): (Option<&str>, Option<&str>),
        temporary: &str,
    ) -> Result<(), String> {
        match done {
            Ok(Written::Done) => Ok(()),
            Ok(Written::Left(why)) => Err(why),
            Err(why) => match self.standing(path, from, to, temporary) {
                Ok(Standing::After) => Ok(()),
                _ => Err(why),
            },
        }
    }

    #[cfg(test)]
    fn write(&self, change: &Change, temporary: &str) -> Result<Written, String> {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let place = self.place(&change.path, change.before.is_none())?;
        let found = place.read(&place.name)?;
        let becomes = match change.onto(found.as_ref().map(|found| &found.bytes[..])) {
            Ok(becomes) => becomes,
            Err(why) => return Ok(Written::Left(why)),
        };
        if let Some(found) = &found {
            found.editable()?;
        }
        place.swap(found.as_ref(), becomes.as_deref(), temporary)
    }

    fn undo(&self, change: &Change, temporary: &str) -> Result<Written, String> {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let place = self.place(&change.path, false)?;
        let Some(found) = place.read(&place.name)? else {
            return Ok(Written::Left(GONE.to_owned()));
        };
        if digest(&found.bytes) != change.after {
            return Ok(Written::Left(CHANGED_SINCE.to_owned()));
        }
        found.editable()?;
        let becomes = change.undone(&found.bytes)?;
        place.swap(Some(&found), becomes.as_deref(), temporary)
    }

    pub(crate) fn would_revert(&self, newest_first: &[&Change]) -> Result<(), String> {
        let Some(path) = newest_first.first().map(|change| &change.path) else {
            return Ok(());
        };
        let place = self.place(path, false)?;
        let found = place.read(&place.name)?.ok_or(GONE)?;
        found.editable()?;
        let mut now = Some(found.bytes);
        for change in newest_first {
            let bytes = now.ok_or(GONE)?;
            if digest(&bytes) != change.after {
                return Err(CHANGED_SINCE.to_owned());
            }
            now = change.undone(&bytes)?;
        }
        Ok(())
    }

    pub(crate) fn open_elsewhere(&self, path: &str) -> bool {
        self.place(path, false)
            .is_ok_and(|place| place.held(&place.name))
    }

    pub(crate) fn holds(&self, path: &str, hash: &str) -> bool {
        let found = self
            .target(path)
            .and_then(|(relative, _)| self.current(&relative, path));
        match found {
            Ok(Some(found)) => digest(&found.bytes) == hash,
            Ok(None) => hash.is_empty(),
            Err(_) => false,
        }
    }

    pub(crate) fn standing_of(
        &self,
        path: &str,
        was: Option<&[u8]>,
        put: Option<&[u8]>,
        temporary: &str,
    ) -> Result<Standing, String> {
        let (was, put) = (was.map(digest), put.map(digest));
        self.standing(path, was.as_deref(), put.as_deref(), temporary)
    }

    pub(crate) fn transfer(
        &self,
        path: &str,
        was: Option<&[u8]>,
        put: Option<&[u8]>,
        temporary: &str,
    ) -> Result<(), String> {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let place = self.place(path, was.is_none())?;
        let found = place.read(&place.name)?;
        if found.as_ref().map(|found| &found.bytes[..]) != was {
            return Err(CHANGED_SINCE.to_owned());
        }
        if found.is_none() && put.is_none() {
            return Ok(());
        }
        if let Some(found) = &found {
            found.editable()?;
        }
        match place.swap(found.as_ref(), put, temporary)? {
            Written::Done => Ok(()),
            Written::Left(why) => Err(why),
        }
    }

    pub(crate) fn standing(
        &self,
        path: &str,
        before: Option<&str>,
        after: Option<&str>,
        temporary: &str,
    ) -> Result<Standing, String> {
        let _one = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
        let (relative, _) = self.target(path)?;
        let folder = relative.parent().unwrap_or(Path::new(""));
        if matches!(self.folder(folder), Err(Errno::NOENT)) {
            return Ok(if before.is_none() {
                Standing::Before
            } else {
                Standing::Unknown
            });
        }
        let place = self.place(path, false)?;
        let hash = |name: &str| -> Result<Option<String>, String> {
            Ok(place.read(name)?.map(|found| digest(&found.bytes)))
        };
        let (now, spare) = (hash(&place.name)?, hash(temporary)?);
        let (now, spare) = (now.as_deref(), spare.as_deref());
        let clear = || match spare {
            Some(_) => place.remove(temporary),
            None => Ok(()),
        };
        if now == after {
            return match spare {
                Some(kept)
                    if before.is_some_and(|before| before != kept || place.held(temporary)) =>
                {
                    let flags = if now.is_some() {
                        RenameFlags::EXCHANGE
                    } else {
                        RenameFlags::NOREPLACE
                    };
                    place.rename(temporary, &place.name, flags)?;
                    if now.is_some() {
                        place.remove(temporary)?;
                    }
                    Ok(Standing::Changed)
                }
                _ => clear().map(|()| Standing::After),
            };
        }
        if now == before {
            return clear().map(|()| Standing::Before);
        }
        match spare {
            Some(kept) if Some(kept) == after => clear().map(|()| Standing::Changed),
            Some(kept) if Some(kept) == before => clear().map(|()| Standing::Unknown),
            _ => Ok(Standing::Unknown),
        }
    }
}

const GONE: &str = "it is no longer there";
pub(crate) const CHANGED_SINCE: &str = "it was changed after Ren edited it";
pub(crate) const CHANGED: &str = "the file changed after you read it; read it again";
const NETWORK: &str = "files on a network folder are not edited";
pub(crate) const OPEN: &str = "another program has it open for writing";
const AFTER: &str = "another program changed it just after Ren wrote it";
const F_SETSIG: libc::c_int = 10;

#[allow(unsafe_code)]
fn open_for_writing(file: &File) -> bool {
    let fcntl = |command: libc::c_int, argument: libc::c_int| unsafe {
        libc::fcntl(file.as_raw_fd(), command, argument)
    };
    if fcntl(F_SETSIG, libc::SIGURG) != 0 || fcntl(libc::F_SETLEASE, libc::F_RDLCK) != 0 {
        return std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock;
    }
    fcntl(libc::F_SETLEASE, libc::F_UNLCK);
    false
}

#[cfg(debug_assertions)]
fn crash(moment: &str) {
    if std::env::var("REN_CRASH_EDIT").is_ok_and(|wanted| wanted == moment) {
        std::process::abort();
    }
}

fn refused(error: Errno) -> String {
    match error {
        Errno::LOOP | Errno::XDEV => "symbolic links are not followed".to_owned(),
        Errno::NOENT => MISSING.to_owned(),
        Errno::NOTDIR => "a file is where a folder is needed".to_owned(),
        Errno::ACCESS | Errno::PERM | Errno::ROFS => "the folder cannot be written".to_owned(),
        Errno::NOSPC | Errno::DQUOT => "the disk is full".to_owned(),
        other => format!("cannot write: {other}"),
    }
}

impl Found {
    fn editable(&self) -> Result<(), String> {
        if self.mode & 0o200 == 0 {
            return Err("the file is read-only".to_owned());
        }
        if self.mode & 0o7000 != 0 {
            return Err("the file has special permissions, which an edit would lose".to_owned());
        }
        Ok(())
    }

    fn dress(&self, file: &File) -> Result<(), String> {
        let theirs = "the file belongs to another user or group";
        let made = file.metadata().map_err(|error| error.to_string())?;
        if made.uid() != self.owner.0 {
            return Err(theirs.to_owned());
        }
        if made.gid() != self.owner.1 {
            fchown(file, None, Some(Gid::from_raw(self.owner.1))).map_err(|_| theirs.to_owned())?;
        }
        fchmod(file, Mode::from_raw_mode(self.mode)).map_err(refused)
    }
}

impl Place {
    fn read(&self, name: &str) -> Result<Option<Found>, String> {
        let opened = openat2(
            &self.parent,
            name,
            OFlags::RDONLY | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
        );
        let file = match opened {
            Ok(file) => File::from(file),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(refused(error)),
        };
        let metadata = file.metadata().map_err(|error| error.to_string())?;
        if !metadata.is_file() {
            return Err("not a regular file".to_owned());
        }
        if metadata.nlink() > 1 {
            return Err("the file is also linked under another name".to_owned());
        }
        let mut names = [0_u8; 4096];
        let length = match flistxattr(&file, &mut names[..]) {
            Ok(length) => length,
            Err(Errno::OPNOTSUPP) => 0,
            Err(_) => return Err("the file's attributes cannot be read".to_owned()),
        };
        if names[..length]
            .split(|byte| *byte == 0)
            .any(|name| !name.is_empty() && !name.starts_with(b"security."))
        {
            return Err("the file has extra attributes, which an edit would lose".to_owned());
        }
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err("the file is larger than 2 MiB".to_owned());
        }
        Ok(Some(Found {
            bytes,
            mode: metadata.permissions().mode() & 0o7777,
            owner: (metadata.uid(), metadata.gid()),
        }))
    }

    fn held(&self, name: &str) -> bool {
        let opened = openat(
            &self.parent,
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
            Mode::empty(),
        );
        match opened {
            Ok(file) => open_for_writing(&File::from(file)),
            Err(error) => error == Errno::WOULDBLOCK,
        }
    }

    fn reread(&self, becomes: Option<&[u8]>) -> Written {
        let lost = becomes
            .is_some_and(|put| !matches!(self.read(&self.name), Ok(Some(now)) if now.bytes == put));
        match lost {
            true => Written::Left(AFTER.to_owned()),
            false => Written::Done,
        }
    }

    fn rename(&self, from: &str, to: &str, flags: RenameFlags) -> Result<(), String> {
        renameat_with(&self.parent, from, &self.parent, to, flags).map_err(
            |error| match error {
                Errno::INVAL | Errno::NOSYS => "this disk cannot swap files safely".to_owned(),
                other => refused(other),
            },
        )?;
        fsync(&self.parent).map_err(refused)
    }

    fn remove(&self, name: &str) -> Result<(), String> {
        unlinkat(&self.parent, name, AtFlags::empty())
            .and_then(|()| fsync(&self.parent))
            .map_err(refused)
    }

    fn fill(&self, name: &str, bytes: &[u8], like: Option<&Found>) -> Result<(), String> {
        let mode = Mode::from_raw_mode(if like.is_some() { 0o600 } else { 0o666 });
        let opened = openat(
            &self.parent,
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            mode,
        );
        let mut file = File::from(opened.map_err(refused)?);
        let filled = file
            .write_all(bytes)
            .map_err(|error| error.to_string())
            .and_then(|()| like.map_or(Ok(()), |like| like.dress(&file)))
            .and_then(|()| fsync(&file).map_err(refused));
        if filled.is_err() {
            let _ = self.remove(name);
        }
        filled
    }

    fn swap(
        &self,
        was: Option<&Found>,
        becomes: Option<&[u8]>,
        temporary: &str,
    ) -> Result<Written, String> {
        if was.is_some() && self.held(&self.name) {
            return Ok(Written::Left(OPEN.to_owned()));
        }
        if let Some(bytes) = becomes {
            self.fill(temporary, bytes, was)?;
        }
        #[cfg(debug_assertions)]
        crash("filled");
        let (Some(was), name) = (was, self.name.as_str()) else {
            return match self.rename(temporary, &self.name, RenameFlags::NOREPLACE) {
                Ok(()) => Ok(self.reread(becomes)),
                Err(error) => {
                    self.remove(temporary)?;
                    Err(error)
                }
            };
        };
        let (from, to, flags) = match becomes {
            Some(_) => (temporary, name, RenameFlags::EXCHANGE),
            None => (name, temporary, RenameFlags::NOREPLACE),
        };
        if let Err(error) = self.rename(from, to, flags) {
            if becomes.is_some() {
                self.remove(temporary)?;
            }
            return Err(error);
        }
        #[cfg(debug_assertions)]
        crash("swapped");
        self.confirm(was, becomes, temporary)
    }

    fn confirm(
        &self,
        was: &Found,
        becomes: Option<&[u8]>,
        temporary: &str,
    ) -> Result<Written, String> {
        let name = self.name.as_str();
        let flags = match becomes {
            Some(_) => RenameFlags::EXCHANGE,
            None => RenameFlags::NOREPLACE,
        };
        let held = self.held(temporary);
        let same = !held
            && self
                .read(temporary)
                .is_ok_and(|taken| taken.is_some_and(|taken| taken.bytes == was.bytes));
        if same {
            self.remove(temporary)?;
            #[cfg(debug_assertions)]
            crash("cleared");
            return Ok(self.reread(becomes));
        }
        self.rename(temporary, name, flags)?;
        if becomes.is_some() {
            self.remove(temporary)?;
        }
        let why = match held {
            true => OPEN,
            false => "it was changed at the same moment",
        };
        Ok(Written::Left(why.to_owned()))
    }
}

#[cfg(test)]
mod tests;
