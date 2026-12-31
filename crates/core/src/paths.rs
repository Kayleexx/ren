//! Data and config locations, owner-only permissions and the single-daemon lock.
//! The data directory must be on a local filesystem; network filesystems are unsupported.

use crate::config::ConfigPath;
use std::{
    ffi::OsString,
    fs::{self, DirBuilder, File, OpenOptions, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[derive(Debug, thiserror::Error)]
pub enum PathError {
    #[error("cannot locate a directory: set HOME or pass the path explicitly")]
    NoHome,
    #[error("cannot access {path}: {source}")]
    Io { path: PathBuf, source: io::Error },
    #[error("{path} is accessible to other users; run: chmod 700 {path}")]
    Insecure { path: PathBuf },
    #[error("{path} is not a directory")]
    NotDirectory { path: PathBuf },
    #[error("another Ren daemon already owns {path}")]
    AlreadyRunning { path: PathBuf },
}

fn io_error(path: &Path) -> impl FnOnce(io::Error) -> PathError {
    let path = path.to_owned();
    move |source| PathError::Io { path, source }
}

/// Explicit path, then `override_variable`, then the XDG base, then `HOME`.
fn locate(
    explicit: Option<PathBuf>,
    env: impl Fn(&str) -> Option<OsString>,
    override_variable: &str,
    xdg_variable: &str,
    home_suffix: &str,
    leaf: &str,
) -> Result<(PathBuf, bool), PathError> {
    let set = |name: &str| env(name).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(path) = explicit.or_else(|| set(override_variable)) {
        return Ok((path, true));
    }
    // The XDG specification says relative base directories are ignored.
    let base = set(xdg_variable)
        .filter(|path| path.is_absolute())
        .or_else(|| set("HOME").map(|home| home.join(home_suffix)))
        .ok_or(PathError::NoHome)?;
    Ok((base.join(leaf), false))
}

pub fn config_path(
    explicit: Option<PathBuf>,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<ConfigPath, PathError> {
    let (path, explicit) = locate(
        explicit,
        env,
        "REN_CONFIG",
        "XDG_CONFIG_HOME",
        ".config",
        "ren/config.toml",
    )?;
    Ok(ConfigPath { path, explicit })
}

#[derive(Clone, Debug)]
pub struct DataDir(PathBuf);

impl DataDir {
    pub fn resolve(
        explicit: Option<PathBuf>,
        env: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Self, PathError> {
        let (path, _) = locate(
            explicit,
            env,
            "REN_DATA_DIR",
            "XDG_DATA_HOME",
            ".local/share",
            "ren",
        )?;
        Ok(Self(path))
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn database_path(&self) -> PathBuf {
        self.0.join("ren.db")
    }

    pub fn log_path(&self) -> PathBuf {
        self.0.join("rend.log")
    }

    pub fn socket_path(&self) -> PathBuf {
        self.0.join("rend.sock")
    }

    /// Reports whether the directory exists, failing if others can access it.
    pub fn check(&self) -> Result<bool, PathError> {
        let metadata = match fs::metadata(&self.0) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(io_error(&self.0)(error)),
        };
        if !metadata.is_dir() {
            return Err(PathError::NotDirectory {
                path: self.0.clone(),
            });
        }
        // Existing permissions are never changed: the path may be a directory the user shares.
        if metadata.permissions().mode() & 0o077 != 0 {
            return Err(PathError::Insecure {
                path: self.0.clone(),
            });
        }
        Ok(true)
    }

    /// Creates the directory, owner-only, if it does not exist.
    pub fn ensure(&self) -> Result<(), PathError> {
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.0)
            .map_err(io_error(&self.0))?;
        self.check().map(|_| ())
    }

    /// Creates the directory if needed and takes exclusive daemon ownership of it.
    pub fn lock(self) -> Result<DataDirLock, PathError> {
        self.ensure()?;

        let anchor = File::open(&self.0).map_err(io_error(&self.0))?;
        match anchor.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(PathError::AlreadyRunning { path: self.0 });
            }
            Err(TryLockError::Error(error)) => return Err(io_error(&self.0)(error)),
        }

        let path = self.0.join("rend.lock");
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path)
            .map_err(io_error(&path))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                return Err(PathError::AlreadyRunning { path: self.0 });
            }
            Err(TryLockError::Error(error)) => return Err(io_error(&path)(error)),
        }
        file.set_len(0)
            .and_then(|()| writeln!(file, "{}", std::process::id()))
            .map_err(io_error(&path))?;
        Ok(DataDirLock {
            directory: self,
            file,
            anchor,
        })
    }
}

/// Proof of exclusive ownership. The kernel releases it if the process dies.
#[derive(Debug)]
pub struct DataDirLock {
    directory: DataDir,
    file: File,
    anchor: File,
}

impl Drop for DataDirLock {
    fn drop(&mut self) {
        // A child being spawned briefly shares the file, so closing alone may not unlock it.
        let _ = self.file.unlock();
        let _ = self.anchor.unlock();
    }
}

impl DataDirLock {
    pub fn directory(&self) -> &DataDir {
        &self.directory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn resolution_precedence() -> TestResult {
        let env = |name: &str| match name {
            "HOME" => Some("/home/u".into()),
            "XDG_DATA_HOME" => Some("relative".into()),
            _ => None,
        };
        assert_eq!(
            DataDir::resolve(None, env)?.path(),
            Path::new("/home/u/.local/share/ren")
        );
        assert_eq!(
            DataDir::resolve(Some("/x".into()), env)?.path(),
            Path::new("/x")
        );
        assert!(matches!(
            DataDir::resolve(None, |_| None),
            Err(PathError::NoHome)
        ));
        Ok(())
    }

    #[test]
    fn only_one_owner_and_release_on_drop() -> TestResult {
        let temp = tempfile::tempdir()?;
        let directory = DataDir(temp.path().join("data"));
        let first = directory.clone().lock()?;
        assert!(matches!(
            directory.clone().lock(),
            Err(PathError::AlreadyRunning { .. })
        ));
        drop(first);
        directory.lock()?;
        Ok(())
    }

    #[test]
    fn deleting_lock_file_by_hand_does_not_admit_second_owner() -> TestResult {
        let temp = tempfile::tempdir()?;
        let directory = DataDir(temp.path().join("data"));
        let first = directory.clone().lock()?;
        fs::remove_file(directory.0.join("rend.lock"))?;
        assert!(matches!(
            directory.clone().lock(),
            Err(PathError::AlreadyRunning { .. })
        ));
        drop(first);
        directory.lock()?;
        Ok(())
    }

    #[test]
    fn a_child_still_holding_the_files_cannot_keep_the_folder() -> TestResult {
        let temp = tempfile::tempdir()?;
        let directory = DataDir(temp.path().join("data"));
        let first = directory.clone().lock()?;
        let held = (first.file.try_clone()?, first.anchor.try_clone()?);
        drop(first);
        directory.lock()?;
        drop(held);
        Ok(())
    }

    #[test]
    fn shared_directory_is_refused_and_left_untouched() -> TestResult {
        let temp = tempfile::tempdir()?;
        fs::set_permissions(temp.path(), fs::Permissions::from_mode(0o755))?;
        let directory = DataDir(temp.path().to_owned());
        assert!(matches!(directory.lock(), Err(PathError::Insecure { .. })));
        assert_eq!(
            fs::metadata(temp.path())?.permissions().mode() & 0o777,
            0o755
        );
        Ok(())
    }
}
