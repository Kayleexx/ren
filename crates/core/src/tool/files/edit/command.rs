use super::*;
use crate::tool::GENERATED;
use std::{
    os::unix::fs::MetadataExt,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub(crate) struct Taken {
    pub path: String,
    pub before: Option<Vec<u8>>,
    pub base: Option<Vec<u8>>,
    pub content: Option<Vec<u8>>,
    pub risk: Option<String>,
    pub diff: String,
    pub added: u32,
    pub removed: u32,
    pub mode: Option<u32>,
}

#[derive(Debug)]
pub(crate) enum Took {
    Kept(Box<Taken>),
    Same,
    Ignored,
    Built(String),
}

impl Sandbox {
    pub(crate) fn drafted(&self, path: &str) -> bool {
        self.target(path)
            .is_ok_and(|(relative, _)| self.layer.get(&relative).is_some())
    }

    pub(crate) fn saved_since(&self, path: &str, began: SystemTime) -> bool {
        let Ok((relative, _)) = self.target(path) else {
            return false;
        };
        if self.drafted(path) {
            return false;
        }
        let Ok(found) = std::fs::symlink_metadata(self.root.join(relative)) else {
            return false;
        };
        let since = Duration::new(found.ctime().unsigned_abs(), found.ctime_nsec() as u32);
        UNIX_EPOCH + since >= began
    }

    pub(crate) fn passed_over(&self, path: &str, folder: bool) -> Option<Took> {
        let mut parts = Path::new(path)
            .components()
            .filter_map(|part| part.as_os_str().to_str());
        let cache = Path::new(path)
            .components()
            .any(|part| part.as_os_str() == "__pycache__");
        if cache || self.is_ignored(Path::new(path), folder) {
            return Some(Took::Ignored);
        }
        let generated = parts.find(|part| GENERATED.contains(part))?;
        let new = match folder {
            true => !self.root.join(path).is_dir(),
            false => self.disk(path).ok().flatten().is_none(),
        };
        new.then(|| Took::Built(format!("{generated}/ (build output)")))
    }

    pub(crate) fn taken(
        &self,
        path: &str,
        content: Option<Vec<u8>>,
        made: u32,
    ) -> Result<Took, String> {
        if let Some(passed) = self.passed_over(path, false) {
            return Ok(passed);
        }
        let (relative, shown) = self.target(path)?;
        let found = match self.disk(path)? {
            None if self.layer.get(&relative).is_none() => None,
            _ => self.current(&relative, path)?,
        };
        let before = found.as_ref().map(|found| found.bytes.clone());
        if before == content {
            return Ok(Took::Same);
        }
        if let Some(found) = &found {
            found.editable()?;
        }
        let base = self.disk(path)?;
        let (diff, added, removed) = crate::draft::diff(before.as_deref(), content.as_deref());
        let risk = content.as_ref().and_then(|content| {
            let was = String::from_utf8_lossy(before.as_deref().unwrap_or_default()).into_owned();
            let becomes = String::from_utf8_lossy(content);
            let mut masked = becomes.clone().into_owned().into_bytes();
            mask::mask(&mut masked, self.known());
            if masked != becomes.as_bytes() && !was.contains(&*becomes) {
                return Some("the new text looks like it holds a secret".to_owned());
            }
            let hunk = Hunk {
                first: 1,
                diff: String::new(),
                added: added as usize,
                removed: removed as usize,
                from: 0,
                until: 0,
            };
            let mode = found.as_ref().map_or(0o644, |found| found.mode);
            let mode = mode | (made & 0o111);
            self.risk(&relative, &was, &becomes, &hunk, mode)
        });
        Ok(Took::Kept(Box::new(Taken {
            path: shown,
            before,
            base,
            content,
            risk,
            diff,
            added,
            removed,
            mode: (made != 0).then_some(made),
        })))
    }
}
