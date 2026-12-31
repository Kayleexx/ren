use super::{StorageError, Tx, draft::open_of, parse_id};
use crate::tool::Overrides;
use protocol::RunId;
use rusqlite::{Connection, OptionalExtension, params};

type Content = Option<Vec<u8>>;

const OWN: &str = "SELECT EXISTS (SELECT 1 FROM runs r JOIN runs p ON p.id = r.parent_run
     WHERE r.id = ?1 AND p.asked = 0)";

const VIEW: &str = "SELECT f.path,
         CASE WHEN NOT ?3 THEN f.content WHEN s.run_id IS NULL THEN f.base ELSE s.content END
     FROM draft_files f LEFT JOIN seen_files s ON s.run_id = ?1 AND s.path = f.path
     WHERE f.draft_id = ?2 AND (?4 IS NULL OR f.path = ?4)
         AND (f.base IS NOT NULL OR f.content IS NOT NULL) ORDER BY f.path";

pub(super) fn keeps_own(connection: &Connection, run: RunId) -> Result<bool, StorageError> {
    Ok(connection.query_row(OWN, [run.to_string()], |row| row.get(0))?)
}

fn rows(
    connection: &Connection,
    draft: &str,
    run: RunId,
    path: Option<&str>,
) -> Result<Overrides, StorageError> {
    let own = keeps_own(connection, run)?;
    let mut statement = connection.prepare_cached(VIEW)?;
    let found = statement
        .query_map(params![run.to_string(), draft, own, path], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<Result<_, _>>()?;
    Ok(found)
}

pub(super) fn view(
    connection: &Connection,
    draft: &str,
    run: RunId,
) -> Result<Overrides, StorageError> {
    rows(connection, draft, run, None)
}

pub(super) fn held(
    connection: &Connection,
    draft: &str,
    run: RunId,
    path: &str,
) -> Result<Option<Content>, StorageError> {
    Ok(rows(connection, draft, run, Some(path))?
        .pop()
        .map(|(_, content)| content))
}

fn keep(tx: &Tx<'_>, run: RunId, path: &str, content: Option<&[u8]>) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO seen_files (run_id, path, content) VALUES (?1, ?2, ?3)
         ON CONFLICT (run_id, path) DO UPDATE SET content = excluded.content",
        params![run.to_string(), path, content],
    )?;
    Ok(())
}

pub(super) fn copy(tx: &Tx<'_>, parent: RunId, child: RunId) -> Result<(), StorageError> {
    let Some(draft) = open_of(tx, parent)? else {
        return Ok(());
    };
    if keeps_own(tx, child)? {
        for (path, content) in view(tx, &draft, parent)? {
            keep(tx, child, &path, content.as_deref())?;
        }
    }
    Ok(())
}

pub(crate) fn merge(
    before: Option<&[u8]>,
    mine: Option<&[u8]>,
    now: Option<&[u8]>,
) -> Option<Content> {
    if now == before || now == mine {
        return Some(mine.map(<[u8]>::to_vec));
    }
    let (before, mine, now) = (before?, mine?, now?);
    if [before, mine, now].into_iter().any(crate::draft::binary) {
        return None;
    }
    diffy::merge_bytes(before, mine, now).ok().map(Some)
}

pub(super) fn wrote(
    tx: &Tx<'_>,
    draft: &str,
    run: RunId,
    path: &str,
    before: Option<&[u8]>,
    after: Option<&[u8]>,
) -> Result<(), StorageError> {
    tx.execute(
        "DELETE FROM clashes WHERE draft_id = ?1 AND run_id = ?2 AND path = ?3",
        params![draft, run.to_string(), path],
    )?;
    if !keeps_own(tx, run)? {
        return Ok(());
    }
    keep(tx, run, path, after)?;
    let mut below = run;
    while let Some(above) = tx
        .query_row(
            "SELECT parent_run FROM runs WHERE id = ?1",
            [below.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten()
    {
        let above: RunId = parse_id(above)?;
        if !keeps_own(tx, above)? {
            break;
        }
        let theirs = held(tx, draft, above, path)?.flatten();
        if let Some(both) = merge(before, after, theirs.as_deref()) {
            keep(tx, above, path, both.as_deref())?;
        }
        below = above;
    }
    Ok(())
}

pub(super) fn clashed(
    tx: &Tx<'_>,
    draft: &str,
    run: RunId,
    path: &str,
    mine: Option<&[u8]>,
    now: Option<&[u8]>,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT OR IGNORE INTO draft_files (draft_id, path) VALUES (?1, ?2)",
        params![draft, path],
    )?;
    tx.execute(
        "INSERT OR REPLACE INTO clashes (draft_id, run_id, path, content) VALUES (?1, ?2, ?3, ?4)",
        params![draft, run.to_string(), path, mine],
    )?;
    keep(tx, run, path, now)
}
