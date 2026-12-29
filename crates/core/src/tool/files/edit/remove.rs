use super::*;

impl Sandbox {
    pub(crate) fn stage_remove(&self, path: &str, to: Option<&str>) -> Result<Staged, String> {
        let (relative, shown) = self.target(path)?;
        let found = self.current(&relative, path)?.ok_or(MISSING)?;
        found.editable()?;
        let before = Some(digest(&found.bytes));
        let text = std::str::from_utf8(&found.bytes)
            .ok()
            .filter(|text| !text.contains('\0'));
        let Some(to) = to else {
            let diff = match text {
                Some(text) if text.len() <= MAX_SHOWN => {
                    let mut diff = String::new();
                    lines(text)
                        .iter()
                        .for_each(|line| show(&mut diff, '-', line));
                    diff
                }
                Some(_) => "deletes a file too long to show\n".to_owned(),
                None => "deletes a binary file\n".to_owned(),
            };
            let removed = text.map_or(0, |text| text.lines().count() as u32);
            return Ok(Staged {
                change: Change {
                    path: shown,
                    from: None,
                    at: 0,
                    old: String::new(),
                    new: String::new(),
                    before,
                    after: String::new(),
                },
                first: 1,
                diff,
                added: 0,
                removed,
                risk: None,
            });
        };
        let (dest, moved) = self.target(to)?;
        self.free(&dest)?;
        let content = text.unwrap_or_default();
        let unchanged = Hunk {
            first: 1,
            diff: String::new(),
            added: 0,
            removed: 0,
            from: 0,
            until: 0,
        };
        Ok(Staged {
            risk: self.risk(&dest, content, content, &unchanged, found.mode),
            change: Change {
                path: moved,
                from: Some(shown.clone()),
                at: 0,
                old: String::new(),
                new: String::new(),
                after: before.clone().unwrap_or_default(),
                before,
            },
            first: 1,
            diff: format!("moved from {shown}\n"),
            added: 0,
            removed: 0,
        })
    }

    pub(super) fn free(&self, relative: &Path) -> Result<(), String> {
        match self.open(relative) {
            Err(error) if error == MISSING => {}
            Err(error) => return Err(error),
            Ok(file) if file.metadata().is_ok_and(|meta| meta.len() == 0) => {
                return Err(
                    "the file exists and is empty; use edit_file with an empty `old`".to_owned(),
                );
            }
            Ok(_) => return Err("the file already exists".to_owned()),
        }
        let mut near = relative;
        while let Some(parent) = near.parent() {
            near = parent;
            match self.folder(near) {
                Ok(_) => break,
                Err(Errno::NOENT) => {}
                Err(error) => return Err(refused(error)),
            }
        }
        if crate::watch::remote(&self.root.join(near)) {
            return Err(NETWORK.to_owned());
        }
        Ok(())
    }
}
