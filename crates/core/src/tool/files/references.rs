use super::*;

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
        if found.len() > MAX_REFERENCES {
            break;
        }
    }
    found
}

const SOURCES_BYTES: usize = 20 * 1024 * 1024;

impl Sandbox {
    pub(crate) fn sources(&self) -> Vec<(String, String)> {
        let Ok((files, _)) = self.files(PathBuf::from("."), Some(&mut Skipped::default())) else {
            return Vec::new();
        };
        let mut room = SOURCES_BYTES;
        let mut found = Vec::new();
        for child in files {
            let path = child.display().to_string();
            if !crate::receipt::coded(&path) {
                continue;
            }
            let large = std::fs::metadata(self.root.join(&child))
                .is_ok_and(|found| found.len() > MAX_FILE_BYTES);
            if large {
                continue;
            }
            let Some(content) = self.current_bytes(&path) else {
                continue;
            };
            let Some(left) = room.checked_sub(content.len()) else {
                break;
            };
            room = left;
            if let Ok(text) = String::from_utf8(content) {
                found.push((path, text));
            }
        }
        found
    }

    pub fn find(&self, query: &str, contents: bool) -> Vec<FileHit> {
        let query = query.trim().to_lowercase();
        let deadline = Instant::now() + SEARCH_TIME;
        let Ok((files, _)) = self.files(PathBuf::from("."), None) else {
            return Vec::new();
        };
        let mut named: Vec<String> = files
            .iter()
            .map(|child| child.display().to_string())
            .filter(|path| {
                let lower = path.to_lowercase();
                query.split_whitespace().all(|word| lower.contains(word))
            })
            .collect();
        let skim = skim(&query, true);
        let inside = if contents && query.chars().count() >= 3 {
            let files = self
                .files(PathBuf::from("."), Some(&mut Skipped::default()))
                .map_or_else(|_| Vec::new(), |(files, _)| files);
            Self::scan(&files, MAX_HITS, deadline, |child| {
                let mut hit = Vec::new();
                let _ = self.matching(
                    child,
                    &query,
                    true,
                    skim.as_ref(),
                    deadline,
                    |number, _, line| {
                        hit.push(FileHit {
                            path: child.display().to_string(),
                            line: u32::try_from(number).ok(),
                            excerpt: line.chars().take(120).collect(),
                        });
                        false
                    },
                );
                hit
            })
            .0
        } else {
            Vec::new()
        };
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
