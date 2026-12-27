use std::{
    collections::BTreeMap,
    fs::File,
    io::{Seek, Write},
    path::{Path, PathBuf},
    sync::{Arc, PoisonError, RwLock},
};

pub(crate) type Overrides = Vec<(String, Option<Vec<u8>>)>;

type Held = BTreeMap<PathBuf, Option<Arc<[u8]>>>;

#[derive(Clone, Debug, Default)]
pub(crate) struct Layer(Arc<RwLock<Held>>);

impl Layer {
    pub(crate) fn reset(&self, held: Overrides) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        for (path, content) in held {
            self.put(&path, content);
        }
    }

    pub(crate) fn put(&self, path: &str, content: Option<Vec<u8>>) {
        self.0
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(PathBuf::from(path), content.map(Arc::from));
    }

    pub(crate) fn all(&self) -> Overrides {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|(path, content)| {
                let content = content.as_ref().map(|content| content.to_vec());
                Some((path.to_str()?.to_owned(), content))
            })
            .collect()
    }

    pub(super) fn get(&self, path: &Path) -> Option<Option<Arc<[u8]>>> {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
    }

    pub(super) fn under(&self, folder: &Path) -> Vec<(String, bool, bool)> {
        let held = self.0.read().unwrap_or_else(PoisonError::into_inner);
        let folder = match folder == Path::new(".") {
            true => Path::new(""),
            false => folder,
        };
        held.iter()
            .filter_map(|(path, content)| {
                let mut parts = path.strip_prefix(folder).ok()?.components();
                let name = parts.next()?.as_os_str().to_str()?.to_owned();
                let deeper = parts.next().is_some();
                Some((name, deeper, content.is_some()))
            })
            .collect()
    }

    pub(super) fn open(content: &[u8]) -> Result<File, String> {
        let made = rustix::fs::memfd_create("ren-draft", rustix::fs::MemfdFlags::CLOEXEC)
            .map_err(|error| format!("cannot open: {error}"))?;
        let mut file = File::from(made);
        file.write_all(content)
            .and_then(|()| file.rewind())
            .map_err(|error| format!("cannot open: {error}"))?;
        Ok(file)
    }
}
