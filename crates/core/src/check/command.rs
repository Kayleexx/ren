use super::{Boxed, Limits, Opened, Place, Ran, Scratch, launch, opened, overlays, proxy, survey};
use crate::{draft::QUOTA, tool::Took};
use rustix::fs::{CWD, FileType, Mode, makedev, mknodat};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

const ENTRIES: usize = 100_000;
const OPAQUE: &str = "user.overlay.opaque";

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Made {
    pub path: String,
    pub content: Option<Vec<u8>>,
    pub executable: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Commanded {
    pub ran: Ran,
    pub made: Vec<Made>,
    pub left: Vec<(String, &'static str)>,
    pub built: Vec<String>,
    pub before: BTreeMap<String, Vec<u8>>,
}

const HELD_FILE: u64 = 1 << 20;
const HELD_ALL: u64 = 16 << 20;

fn originals(project: &Path, files: &[PathBuf]) -> BTreeMap<String, Vec<u8>> {
    let mut room = HELD_ALL;
    let mut held = BTreeMap::new();
    for path in files {
        let Ok(file) = File::open(path) else {
            continue;
        };
        let mut bytes = Vec::new();
        let read = file.take(HELD_FILE + 1).read_to_end(&mut bytes);
        if read.is_err() || bytes.len() as u64 > HELD_FILE.min(room) {
            continue;
        }
        let relative = path.strip_prefix(project).ok().and_then(Path::to_str);
        if let Some(relative) = relative {
            room -= bytes.len() as u64;
            held.insert(relative.to_owned(), bytes);
        }
    }
    held
}

pub(crate) async fn command(
    line: &str,
    place: Place<'_>,
    limits: Limits,
    downloads: Option<&Path>,
    passed: impl Fn(&str, bool) -> Option<Took> + Send + 'static,
) -> Result<Commanded, String> {
    let Opened {
        project,
        data,
        home,
    } = opened(&place, limits.spare)?;
    if !overlays().await {
        return Err("running commands needs bubblewrap 0.11 or newer".to_owned());
    }
    let scratch = Scratch::new(&data)?;
    let found = survey(&project).await?;
    let secrets = found.secrets;
    let before = originals(&project, &found.files);
    let under = scratch.0.join("draft");
    lay(&under, &project, place.overrides)
        .map_err(|_| "the draft could not be set up".to_owned())?;
    let boxed = Boxed {
        project: &project,
        copy: None,
        under: Some(&under),
        downloads,
        scratch: &scratch,
        home: home.as_deref(),
        secrets: &secrets,
        replaced: &[],
    };
    let _proxy = match downloads {
        Some(_) => Some(
            proxy::serve(&scratch.0.join("proxy"))
                .map_err(|_| "package downloads could not be set up".to_owned())?,
        ),
        None => None,
    };
    let mut ran = launch(line, &boxed, limits).await?;
    ran.mark = Some(found.mark);
    if ran.unrun.is_some() || ran.code.is_none() {
        return Ok(Commanded {
            ran,
            ..Commanded::default()
        });
    }
    let overrides = place.overrides.to_vec();
    let upper = scratch.0.join("upper");
    let collected = tokio::task::spawn_blocking(move || {
        let mut found = Collected {
            project: &project,
            overrides: &overrides,
            bytes: 0,
            entries: 0,
            done: Commanded::default(),
            passed: &passed,
        };
        found.folder(&upper, Path::new(""))?;
        Ok::<_, String>(found.done)
    })
    .await
    .map_err(|_| "what the command changed could not be read".to_owned())?;
    let mut done = collected?;
    done.ran = ran;
    done.before = before;
    Ok(done)
}

fn holds_a_file(folder: &Path) -> bool {
    let mut pending = vec![folder.to_path_buf()];
    let mut seen = 0;
    while let Some(next) = pending.pop() {
        let Ok(entries) = fs::read_dir(next) else {
            return true;
        };
        for entry in entries.flatten() {
            seen += 1;
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && seen <= ENTRIES => pending.push(entry.path()),
                _ => return true,
            }
        }
    }
    false
}

pub(super) fn lay(
    under: &Path,
    project: &Path,
    overrides: &[(String, Option<Vec<u8>>)],
) -> std::io::Result<()> {
    fs::create_dir_all(under)?;
    let mut ordered: Vec<_> = overrides.iter().collect();
    ordered.sort_by_key(|(_, content)| content.is_none());
    for (path, content) in ordered {
        let path = Path::new(path);
        if !path.components().all(|c| matches!(c, Component::Normal(_))) {
            continue;
        }
        let at = under.join(path);
        let nothing_to_hide = content.is_none()
            && (fs::symlink_metadata(project.join(path)).is_err()
                || at.is_dir()
                || at.ancestors().skip(1).any(|above| above.is_file()));
        if nothing_to_hide {
            continue;
        }
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent)?;
        }
        match content {
            Some(content) => {
                fs::write(&at, content)?;
                if let Ok(found) = fs::symlink_metadata(project.join(path))
                    && found.is_file()
                {
                    fs::set_permissions(&at, fs::Permissions::from_mode(found.mode() & 0o777))?;
                }
            }
            None => mknodat(
                CWD,
                &at,
                FileType::CharacterDevice,
                Mode::from_raw_mode(0o600),
                makedev(0, 0),
            )?,
        }
    }
    Ok(())
}

struct Collected<'a> {
    project: &'a Path,
    overrides: &'a [(String, Option<Vec<u8>>)],
    bytes: u64,
    entries: usize,
    done: Commanded,
    passed: &'a dyn Fn(&str, bool) -> Option<Took>,
}

impl Collected<'_> {
    fn folder(&mut self, upper: &Path, relative: &Path) -> Result<(), String> {
        let unreadable = || "what the command changed could not be read".to_owned();
        let at = upper.join(relative);
        let _ = fs::set_permissions(&at, fs::Permissions::from_mode(0o700));
        let mut names: Vec<_> = fs::read_dir(&at)
            .map_err(|_| unreadable())?
            .filter_map(|entry| Some(entry.ok()?.file_name()))
            .collect();
        names.sort();
        for name in names {
            self.entries += 1;
            if self.entries > ENTRIES {
                let rest = relative.join(&name).to_string_lossy().into_owned();
                let why = "it is past the 100,000 entries Ren reads from one command";
                if self.entries == ENTRIES + 1 {
                    self.done.left.push((rest, why));
                }
                break;
            }
            let child = relative.join(&name);
            let Some(shown) = child.to_str().map(str::to_owned) else {
                let lossy = child.to_string_lossy().into_owned();
                self.done.left.push((lossy, "its name is not plain text"));
                continue;
            };
            if name == ".git" {
                self.done.left.push((shown, "Ren never writes inside .git"));
                continue;
            }
            let found = fs::symlink_metadata(upper.join(&child)).map_err(|_| unreadable())?;
            let kind = found.file_type();
            if kind.is_dir() {
                if self.passed_over(&shown, Some(&upper.join(&child))) {
                    continue;
                }
                if opaque(&upper.join(&child)) {
                    self.cleared(&child, Some(upper));
                }
                self.folder(upper, &child)?;
            } else if kind.is_file() {
                self.file(&upper.join(&child), shown, &found)?;
            } else if std::os::unix::fs::FileTypeExt::is_char_device(&kind) && found.rdev() == 0 {
                if self.project.join(&child).is_dir() {
                    self.cleared(&child, None);
                } else {
                    self.gone(shown);
                }
            } else if !self.passed_over(&shown, None) {
                self.done
                    .left
                    .push((shown, "links and special files are not kept"));
            }
        }
        Ok(())
    }

    fn passed_over(&mut self, path: &str, folder: Option<&Path>) -> bool {
        let Some(passed) = (self.passed)(path, folder.is_some()) else {
            return false;
        };
        if let Took::Built(note) = passed
            && folder.is_none_or(holds_a_file)
            && !self.done.built.contains(&note)
        {
            self.done.built.push(note);
        }
        true
    }

    fn file(&mut self, at: &Path, path: String, found: &fs::Metadata) -> Result<(), String> {
        if self.passed_over(&path, None) {
            return Ok(());
        }
        if found.mode() & 0o6000 != 0 {
            self.done.left.push((path, "it has special permissions"));
            return Ok(());
        }
        if self.bytes + found.len() > QUOTA {
            let why = "a task's unapplied changes may take 500 MiB and it does not fit";
            self.done.left.push((path, why));
            return Ok(());
        }
        self.bytes += found.len();
        let _ = fs::set_permissions(at, fs::Permissions::from_mode(0o600));
        let content = fs::read(at).map_err(|_| format!("cannot read what became of {path}"))?;
        self.done.made.push(Made {
            path,
            content: Some(content),
            executable: found.mode() & 0o111 != 0,
        });
        Ok(())
    }

    fn gone(&mut self, path: String) {
        self.done.made.push(Made {
            path,
            content: None,
            executable: false,
        });
    }

    fn cleared(&mut self, folder: &Path, kept: Option<&Path>) {
        let mut files = BTreeSet::new();
        let mut pending = vec![folder.to_path_buf()];
        while let Some(next) = pending.pop() {
            let Ok(entries) = fs::read_dir(self.project.join(&next)) else {
                continue;
            };
            for entry in entries.flatten().take(ENTRIES) {
                let child = next.join(entry.file_name());
                match entry.file_type() {
                    Ok(kind) if kind.is_dir() => pending.push(child),
                    Ok(_) => files.extend(child.to_str().map(str::to_owned)),
                    Err(_) => {}
                }
            }
        }
        for (path, content) in self.overrides {
            if Path::new(path).starts_with(folder) {
                match content {
                    Some(_) => files.insert(path.clone()),
                    None => files.remove(path),
                };
            }
        }
        for path in files {
            let replaced = kept.is_some_and(|upper| {
                fs::symlink_metadata(upper.join(&path)).is_ok_and(|found| found.is_file())
            });
            if !replaced {
                self.gone(path);
            }
        }
    }
}

fn opaque(folder: &Path) -> bool {
    let mut value = [0u8; 1];
    rustix::fs::lgetxattr(folder, OPAQUE, &mut value)
        .is_ok_and(|read| read == 1 && value[0] == b'y')
}
