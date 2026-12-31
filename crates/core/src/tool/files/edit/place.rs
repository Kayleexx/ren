use super::*;
use crate::draft::QUOTA;
use rustix::fs::{mkdirat, renameat_with, unlinkat};

pub(super) struct Place {
    pub(super) parent: File,
    pub(super) name: String,
}

impl Place {
    pub(super) fn read(&self, name: &str) -> Result<Option<Found>, String> {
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
            Err(Errno::ACCESS) => return Err("the file cannot be read".to_owned()),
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
            .take(QUOTA + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        if bytes.len() as u64 > QUOTA {
            return Err("the file is larger than 500 MiB".to_owned());
        }
        Ok(Some(Found {
            bytes,
            mode: metadata.permissions().mode() & 0o7777,
            owner: (metadata.uid(), metadata.gid()),
        }))
    }

    pub(super) fn held(&self, name: &str) -> bool {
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

    pub(super) fn rename(
        &self,
        _: Permit,
        from: &str,
        to: &str,
        flags: RenameFlags,
    ) -> Result<(), String> {
        renameat_with(&self.parent, from, &self.parent, to, flags).map_err(
            |error| match error {
                Errno::INVAL | Errno::NOSYS => "this disk cannot swap files safely".to_owned(),
                other => refused(other),
            },
        )?;
        fsync(&self.parent).map_err(refused)
    }

    pub(super) fn remove(&self, _: Permit, name: &str) -> Result<(), String> {
        unlinkat(&self.parent, name, AtFlags::empty())
            .and_then(|()| fsync(&self.parent))
            .map_err(refused)
    }

    fn fill(
        &self,
        permit: Permit,
        name: &str,
        bytes: &[u8],
        like: Option<&Found>,
        keep: Option<u32>,
    ) -> Result<(), String> {
        let private = like.is_some() || keep.is_some();
        let mode = Mode::from_raw_mode(if private { 0o600 } else { 0o666 });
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
            .and_then(|()| match (like, keep) {
                (Some(like), _) => like.dress(&file),
                (None, Some(keep)) => {
                    fchmod(&file, Mode::from_raw_mode(keep & 0o777)).map_err(refused)
                }
                (None, None) => Ok(()),
            })
            .and_then(|()| fsync(&file).map_err(refused));
        if filled.is_err() {
            let _ = self.remove(permit, name);
        }
        filled
    }

    pub(super) fn swap(
        &self,
        permit: Permit,
        was: Option<&Found>,
        becomes: Option<&[u8]>,
        keep: Option<u32>,
        temporary: &str,
    ) -> Result<Written, String> {
        if was.is_some() && self.held(&self.name) {
            return Ok(Written::Left(OPEN.to_owned()));
        }
        if let Some(bytes) = becomes {
            self.fill(permit, temporary, bytes, was, keep)?;
        }
        #[cfg(debug_assertions)]
        crash("filled");
        let (Some(was), name) = (was, self.name.as_str()) else {
            return match self.rename(permit, temporary, &self.name, RenameFlags::NOREPLACE) {
                Ok(()) => Ok(self.reread(becomes)),
                Err(error) => {
                    self.remove(permit, temporary)?;
                    Err(error)
                }
            };
        };
        let (from, to, flags) = match becomes {
            Some(_) => (temporary, name, RenameFlags::EXCHANGE),
            None => (name, temporary, RenameFlags::NOREPLACE),
        };
        if let Err(error) = self.rename(permit, from, to, flags) {
            if becomes.is_some() {
                self.remove(permit, temporary)?;
            }
            return Err(error);
        }
        #[cfg(debug_assertions)]
        crash("swapped");
        self.confirm(permit, was, becomes, temporary)
    }

    pub(super) fn confirm(
        &self,
        permit: Permit,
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
            self.remove(permit, temporary)?;
            #[cfg(debug_assertions)]
            crash("cleared");
            return Ok(self.reread(becomes));
        }
        self.rename(permit, temporary, name, flags)?;
        if becomes.is_some() {
            self.remove(permit, temporary)?;
        }
        let why = match held {
            true => OPEN,
            false => "it was changed at the same moment",
        };
        Ok(Written::Left(why.to_owned()))
    }
}

impl Sandbox {
    pub(super) fn made(&self, _: Permit, folder: &Path) -> Result<File, String> {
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
        Ok(held)
    }
}
