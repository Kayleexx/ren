use super::{Database, Entry, Execution, StorageError, parse_id};
use crate::model::{Message, Role};
use protocol::RunId;
use rusqlite::params;
use std::collections::{HashMap, HashSet};

const MAX_FOLDED: u32 = 400;

impl Database {
    pub fn latest_turn(&self, execution: &Execution) -> Result<Vec<Entry>, StorageError> {
        let mut entries = entries(
            &self.connection,
            "SELECT m.run_id, m.role, m.content, m.tool_calls_json, m.tool_call_id,
                 m.invocation_id, m.seq, m.tokens
             FROM session_messages m
             WHERE m.session_id = ?1 AND m.run_id = ?2 AND m.superseded = 0
               AND m.seq >= coalesce((SELECT max(l.seq) FROM session_messages l
                   WHERE l.session_id = ?1 AND l.run_id = ?2 AND l.superseded = 0
                     AND l.role = 'assistant'), 0)
             ORDER BY m.seq",
            execution,
        )?;
        in_call_order(&mut entries);
        Ok(entries)
    }

    #[cfg(test)]
    pub(crate) fn transcript(
        &self,
        execution: &Execution,
        max_bytes: usize,
    ) -> Result<Vec<Entry>, StorageError> {
        transcript(&self.connection, execution, max_bytes)
    }
}

pub(super) fn transcript(
    connection: &rusqlite::Connection,
    execution: &Execution,
    max_bytes: usize,
) -> Result<Vec<Entry>, StorageError> {
    let current = loaded(
        connection,
        "INDEXED BY session_messages_current",
        "+m.session_id = ?1 AND m.run_id = ?2",
        execution,
        usize::MAX,
    )?;
    let spent = current.iter().map(|(_, bytes)| bytes).sum::<usize>();
    let mut others = match max_bytes.checked_sub(spent) {
        Some(room) => loaded(
            connection,
            "INDEXED BY session_messages_sent",
            "m.session_id = ?1 AND m.run_id != ?2 AND r.status = 'completed' AND r.withheld = 0
             AND (r.hurried = 0 OR r.rowid < (SELECT rowid FROM runs WHERE id = ?2))",
            execution,
            room,
        )?,
        None => Vec::new(),
    };
    whole_runs(connection, &mut others)?;
    let mut last: HashMap<RunId, i64> = HashMap::new();
    for (entry, _) in &others {
        let seq = last.entry(entry.run).or_insert(entry.seq);
        *seq = (*seq).max(entry.seq);
    }
    others.sort_by_key(|(entry, _)| (last[&entry.run], entry.seq));
    let mut entries: Vec<Entry> = others
        .into_iter()
        .chain(current.into_iter().rev())
        .map(|(entry, _)| entry)
        .collect();
    in_call_order(&mut entries);
    Ok(entries)
}

fn whole_runs(
    connection: &rusqlite::Connection,
    newest_first: &mut Vec<(Entry, usize)>,
) -> Result<(), StorageError> {
    let mut oldest: HashMap<RunId, i64> = HashMap::new();
    for (entry, _) in newest_first.iter() {
        oldest.insert(entry.run, entry.seq);
    }
    let mut earlier = connection.prepare_cached(
        "SELECT EXISTS (SELECT 1 FROM session_messages INDEXED BY session_messages_current
         WHERE run_id = ?1 AND superseded = 0 AND folded < 2 AND seq < ?2)",
    )?;
    let mut cut = HashSet::new();
    for (run, seq) in oldest {
        if earlier.query_row(params![run.to_string(), seq], |row| row.get(0))? {
            cut.insert(run);
        }
    }
    newest_first.retain(|(entry, _)| !cut.contains(&entry.run));
    Ok(())
}

fn loaded(
    connection: &rusqlite::Connection,
    index: &str,
    which: &str,
    execution: &Execution,
    max_bytes: usize,
) -> Result<Vec<(Entry, usize)>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "SELECT m.run_id, m.role, CASE WHEN m.role = 'assistant' AND m.tool_calls_json IS NULL
                        AND EXISTS (SELECT 1 FROM edits e WHERE e.run_id = r.id
                            AND e.state = 'undone') THEN
                    '[undone: the user undid the file changes made here; do not repeat them unless asked]'
                    || char(10)
                    WHEN r.outdated AND m.role = 'assistant' THEN
                    '[outdated: information behind this answer has changed]' || char(10)
                    ELSE '' END || coalesce(m.shown, m.content),
                m.tool_calls_json, m.tool_call_id, m.invocation_id, m.seq, m.tokens, m.folded
         FROM session_messages m {index}
         CROSS JOIN runs r ON r.id = m.run_id
         WHERE {which} AND m.superseded = 0 AND m.folded < 2
         ORDER BY m.seq DESC"
    ))?;
    let mut rows = statement.query(params![
        execution.session.to_string(),
        execution.run.to_string()
    ])?;
    let mut entries: Vec<(Entry, usize)> = Vec::new();
    let mut bytes = 0;
    while let Some(row) = rows.next()? {
        let run: RunId = parse_id(row.get(0)?)?;
        if bytes > max_bytes && entries.last().is_some_and(|(e, _)| e.run != run) {
            break;
        }
        let role: String = row.get(1)?;
        let calls: Option<String> = row.get(3)?;
        let invocation: Option<String> = row.get(5)?;
        let content: String = row.get(2)?;
        let shortened = row.get::<_, u8>(8)? > 0;
        let size = content.len() + calls.as_ref().map_or(0, String::len);
        bytes += size;
        let entry = Entry {
            run,
            seq: row.get(6)?,
            message: Message {
                role: Role::parse(&role).ok_or(StorageError::Value(role))?,
                content,
                tool_calls: calls
                    .map(|json| serde_json::from_str(&json))
                    .transpose()?
                    .unwrap_or_default(),
                tool_call_id: row.get(4)?,
            },
            invocation: invocation.map(parse_id).transpose()?,
            tokens: row
                .get::<_, Option<i64>>(7)?
                .filter(|_| run == execution.run && !shortened)
                .map(|t| t.unsigned_abs() as usize),
            shortened,
        };
        entries.push((entry, size));
    }
    Ok(entries)
}

pub(super) fn folded(tx: &super::Tx<'_>, run: RunId) -> Result<Vec<String>, StorageError> {
    let mut statement = tx.prepare_cached(
        "SELECT shown FROM session_messages INDEXED BY session_messages_folded
         WHERE run_id = ?1 AND superseded = 0 AND folded = 2 AND shown IS NOT NULL
         ORDER BY seq DESC LIMIT ?2",
    )?;
    let mut lines = statement
        .query_map(params![run.to_string(), MAX_FOLDED], |row| row.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    lines.reverse();
    Ok(lines)
}

fn entries(
    connection: &rusqlite::Connection,
    sql: &str,
    execution: &Execution,
) -> Result<Vec<Entry>, StorageError> {
    let mut statement = connection.prepare_cached(sql)?;
    let rows = statement.query_map(
        params![execution.session.to_string(), execution.run.to_string()],
        |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<i64>>(7)?,
            ))
        },
    )?;
    let mut entries = Vec::new();
    for row in rows {
        let (run, role, content, calls, tool_call_id, invocation, seq, tokens) = row?;
        entries.push(Entry {
            run: parse_id(run)?,
            seq,
            message: Message {
                role: Role::parse(&role).ok_or(StorageError::Value(role))?,
                content,
                tool_calls: calls
                    .map(|json| serde_json::from_str(&json))
                    .transpose()?
                    .unwrap_or_default(),
                tool_call_id,
            },
            invocation: invocation.map(parse_id).transpose()?,
            tokens: tokens.map(|t| t.unsigned_abs() as usize),
            shortened: false,
        });
    }
    Ok(entries)
}

fn in_call_order(entries: &mut [Entry]) {
    let mut rest = entries;
    while let Some((turn, after)) = rest.split_first_mut() {
        let results = after
            .iter()
            .take_while(|e| e.message.role == Role::Tool && e.run == turn.run)
            .count();
        let (results, after) = after.split_at_mut(results);
        let asked = &turn.message.tool_calls;
        results.sort_by_key(|result| {
            asked
                .iter()
                .position(|call| Some(&call.id) == result.message.tool_call_id.as_ref())
        });
        rest = after;
    }
}
