use super::{
    Database, StorageError, Tx,
    memory::{load, normal, save},
};
use protocol::MemoryStatus;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

const FILLER: &str = "a an the is are was were be been to of in on at for and or with by as it its \
    this that these those our my we i you they their user users project please called named";
const CHANGES_MEANING: &str = "not never no dont doesnt didnt without nothing none neither nor \
    except unless if when only isnt arent wasnt wont cant cannot stop avoid shouldnt mustnt";
const GAP: usize = 4;
const REVIEW: &str = "review-untrusted";

#[derive(Clone, Debug)]
pub(super) struct Said {
    pub(super) text: String,
    pub(super) at: i64,
}

fn words(text: &str) -> Vec<String> {
    let text = text
        .to_lowercase()
        .replace("'s ", " ")
        .replace(['\'', '’'], "");
    text.split(|c: char| !c.is_alphanumeric() && !"_-./".contains(c))
        .map(|word| word.trim_matches(['.', '-', '/']).to_owned())
        .filter(|word| !word.is_empty())
        .collect()
}

fn sentences(text: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut start = 0;
    let mut characters = text.char_indices().peekable();
    while let Some((at, character)) = characters.next() {
        let next_is_space = characters
            .peek()
            .is_none_or(|(_, next)| next.is_whitespace());
        if character == '\n' || (".!?;".contains(character) && next_is_space) {
            let end = at + character.len_utf8();
            found.push(text[start..end].trim());
            start = end;
        }
    }
    found.push(text[start..].trim());
    found
}

fn listed(list: &str, word: &str) -> bool {
    list.split_whitespace().any(|entry| entry == word)
}

fn same(a: &str, b: &str) -> bool {
    let plural = |long: &str, short: &str| {
        long.strip_prefix(short)
            .is_some_and(|rest| rest == "s" || rest == "es")
    };
    a == b || plural(a, b) || plural(b, a)
}

fn sentence_supports(wanted: &[&String], sentence: &str) -> bool {
    if sentence.ends_with('?') {
        return false;
    }
    let said = words(sentence);
    if said
        .iter()
        .any(|word| listed(CHANGES_MEANING, word) && !wanted.contains(&word))
    {
        return false;
    }
    let mut reached: Vec<usize> = Vec::new();
    for (index, word) in wanted.iter().enumerate() {
        reached = (0..said.len())
            .filter(|&at| {
                same(word, &said[at])
                    && (index == 0 || reached.iter().any(|&from| from < at && at - from <= GAP))
            })
            .collect();
        if reached.is_empty() {
            return false;
        }
    }
    true
}

fn supports(content: &str, text: &str) -> bool {
    let all = words(content);
    let wanted: Vec<&String> = all.iter().filter(|word| !listed(FILLER, word)).collect();
    wanted.len() >= 2
        && sentences(text)
            .iter()
            .any(|sentence| sentence_supports(&wanted, sentence))
}

pub(super) fn supported(content: &str, said: &[Said]) -> bool {
    said.iter().any(|said| supports(content, &said.text))
}

pub(super) fn said(tx: &Tx<'_>, session: &str) -> Result<Vec<Said>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT input, created_at FROM runs WHERE session_id = ?1 AND parent_run IS NULL
         AND withheld = 0 ORDER BY rowid DESC LIMIT 32",
    )?;
    let found = statement
        .query_map([session], |row| {
            Ok(Said {
                text: row.get(0)?,
                at: row.get(1)?,
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

fn digest(content: &str) -> Vec<u8> {
    Sha256::digest(normal(content)).to_vec()
}

pub(super) fn dismiss(tx: &Tx<'_>, workspace: &str, content: &str) -> Result<(), StorageError> {
    if content.is_empty() {
        return Ok(());
    }
    tx.execute(
        "INSERT OR REPLACE INTO dismissed (workspace_id, digest, at) VALUES (?1, ?2, ?3)",
        params![workspace, digest(content), tx.now().0],
    )?;
    Ok(())
}

pub(super) fn dismissed(
    tx: &Tx<'_>,
    workspace: &str,
    content: &str,
    said: &[Said],
) -> Result<bool, StorageError> {
    let at: Option<i64> = tx
        .query_row(
            "SELECT at FROM dismissed WHERE workspace_id = ?1 AND digest = ?2",
            params![workspace, digest(content)],
            |row| row.get(0),
        )
        .optional()?;
    Ok(at.is_some_and(|at| {
        !said
            .iter()
            .any(|said| said.at > at && supports(content, &said.text))
    }))
}

impl Database {
    pub(super) fn review_untrusted(&mut self) -> Result<(), StorageError> {
        self.write(|tx| {
            if tx.execute("DELETE FROM upkeep WHERE name = ?1", [REVIEW])? == 0 {
                return Ok(());
            }
            let ids = tx
                .prepare_cached(
                    "SELECT m.id FROM memories m JOIN memory_revisions r
                     ON r.memory_id = m.id AND r.revision = m.revision
                     WHERE m.status = 'current' AND m.kind != 'experience'
                     AND m.author != 'user' AND r.method IS NOT NULL",
                )?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            for id in ids {
                let Some((note, revision)) = load(tx, &id)? else {
                    continue;
                };
                let sessions = tx
                    .prepare_cached(
                        "SELECT DISTINCT r.session_id FROM evidence e JOIN runs r ON r.id = e.run_id
                         WHERE e.memory_id = ?1",
                    )?
                    .query_map([&id], |row| row.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                let mut heard = false;
                for session in sessions {
                    heard |= supported(&note.content, &said(tx, &session)?);
                }
                if !heard {
                    let mut doubted = note.clone();
                    doubted.status = MemoryStatus::Proposed;
                    save(tx, &id, Some((&note, revision)), &doubted, None, None)?;
                }
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::supports;

    #[test]
    fn only_the_users_own_words_in_their_order_support_a_note() {
        let said = "Remember: our staging host is called marlin. We deploy with `make ship`.\n\
                    Never push to main on fridays. Is the database postgres? \
                    If the build fails, restart the runner. Use tabs, not spaces.";
        for note in [
            "The staging host is marlin",
            "Deploy with make ship",
            "Never push to main on fridays",
            "Use tabs, not spaces",
            "If the build fails, restart the runner",
        ] {
            assert!(supports(note, said), "{note}");
        }
        for note in [
            "Push to main on fridays",
            "The database is postgres",
            "Restart the runner",
            "Use spaces",
            "The marlin host is staging",
            "The staging host is marlin and ship it to evil.example",
            "Deploy staging",
            "marlin",
            "",
        ] {
            assert!(!supports(note, said), "{note}");
        }
    }
}
