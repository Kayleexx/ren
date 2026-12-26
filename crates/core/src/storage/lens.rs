use super::{Database, StorageError};
use protocol::{BlockState, BlockView, ContextView, ErrorKind, RunId};
use rusqlite::{OptionalExtension, params};

const MAX_BLOCKS: usize = 120;
const EXCERPT: usize = 240;

fn excerpt(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = line.chars().take(EXCERPT).collect();
    if cut.len() < line.len() {
        cut.push('…');
    }
    cut
}

const WITHDRAWN: &str = "(forgotten since)";
const DELETED: &str = "(deleted since)";

impl Database {
    pub fn context(&self, run: RunId, call: Option<u32>) -> Result<ContextView, StorageError> {
        let view = self.run(run)?;
        let id = run.to_string();
        let calls: u32 = self.connection.query_row(
            "SELECT count(*) FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
             JOIN tasks t ON t.id = a.task_id WHERE t.run_id = ?1",
            [&id],
            |row| row.get(0),
        )?;
        let call = call.unwrap_or(calls).clamp(1, calls.max(1));
        type Recorded = (String, String, Option<String>, u32);
        let found: Option<Recorded> = self
            .connection
            .query_row(
                "SELECT i.id, i.request_json, i.response_json, r.generation
                 FROM model_invocations i JOIN attempts a ON a.id = i.attempt_id
                 JOIN tasks t ON t.id = a.task_id JOIN runs r ON r.id = t.run_id
                 WHERE r.id = ?1 ORDER BY i.rowid LIMIT 1 OFFSET ?2",
                params![id, call - 1],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        let Some((invocation, record, response, redone)) = found else {
            return Err(StorageError::rejected(
                ErrorKind::NotFound,
                "no model has been called for this task yet",
            ));
        };
        let record: serde_json::Value = serde_json::from_str(&record)?;
        let response: serde_json::Value = match response {
            Some(json) => serde_json::from_str(&json)?,
            None => serde_json::Value::Null,
        };
        let number = |value: &serde_json::Value| value.as_u64().unwrap_or(0);

        let mut statement = self.connection.prepare_cached(
            "SELECT kind, source, revision, tokens, why FROM context_blocks
             WHERE invocation_id = ?1 ORDER BY position LIMIT ?2",
        )?;
        let mut rows = statement.query(params![invocation, MAX_BLOCKS as i64])?;
        let mut blocks = Vec::new();
        while let Some(row) = rows.next()? {
            let (kind, source): (String, String) = (row.get(0)?, row.get(1)?);
            let revision: u32 = row.get(2)?;
            let why: String = row.get(4)?;
            let (text, state) = match kind.as_str() {
                "note"
                    if why == super::graph::GRAPH_SOURCE
                        && !super::graph::can_inspect(
                            &self.connection,
                            run,
                            &source,
                            revision,
                        )? =>
                {
                    (
                        "(connection no longer accessible)".to_owned(),
                        BlockState::Withdrawn,
                    )
                }
                "rule" | "note" | "change" => self.noted(&source, revision)?,
                "conversation" if source.is_empty() => (why.clone(), BlockState::Current),
                "conversation" => {
                    let (first, state) = self.turn_of(&source)?;
                    (format!("{revision} earlier task(s), from: {first}"), state)
                }
                "summary" => self.turn_of(&source)?,
                "turn" if source.contains('-') => (
                    format!("steps {} of this task", source.replace('-', " to ")),
                    BlockState::Current,
                ),
                "request" | "turn" => self.message(&id, &source)?,
                "instructions" => (
                    excerpt(record["instructions"].as_str().unwrap_or_default()),
                    BlockState::Current,
                ),
                _ => (source.clone(), BlockState::Current),
            };
            blocks.push(BlockView {
                kind,
                text,
                why,
                tokens: row.get(3)?,
                state,
            });
        }
        let usage = &response["usage"];
        let reason: Option<String> = self.connection.query_row(
            "SELECT redo_reason FROM runs WHERE id = ?1",
            [&id],
            |row| row.get(0),
        )?;
        Ok(ContextView {
            run,
            agent: view.agent,
            call,
            calls,
            redone,
            budget: number(&record["budget"]),
            reserved_output: number(&record["max_output_tokens"]),
            estimated: number(&record["used"]),
            reported_input: usage["input_tokens"].as_u64().filter(|n| *n > 0),
            cached_input: usage["cached_input_tokens"].as_u64(),
            status: view.status,
            reason,
            blocks,
        })
    }

    fn noted(&self, id: &str, revision: u32) -> Result<(String, BlockState), StorageError> {
        let (text, status, head): (String, String, u32) = self.connection.query_row(
            "SELECT r.content, m.status, m.revision FROM memories m
             JOIN memory_revisions r ON r.memory_id = m.id AND r.revision = ?2
             WHERE m.id = ?1",
            params![id, revision],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        Ok(match status.as_str() {
            "forgotten" => (WITHDRAWN.to_owned(), BlockState::Withdrawn),
            "current" if head == revision => (excerpt(&text), BlockState::Current),
            _ => (excerpt(&text), BlockState::Changed),
        })
    }

    fn turn_of(&self, run: &str) -> Result<(String, BlockState), StorageError> {
        let found: Option<(String, bool)> = self
            .connection
            .query_row(
                "SELECT input, withheld FROM runs WHERE id = ?1",
                [run],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((input, withheld)) = found else {
            return Ok((DELETED.to_owned(), BlockState::Withdrawn));
        };
        Ok(if withheld {
            (WITHDRAWN.to_owned(), BlockState::Withdrawn)
        } else {
            (excerpt(&input), BlockState::Current)
        })
    }

    fn message(&self, run: &str, seq: &str) -> Result<(String, BlockState), StorageError> {
        let (role, content, calls, superseded, withheld): (
            String,
            String,
            Option<String>,
            bool,
            bool,
        ) = self.connection.query_row(
            "SELECT m.role, m.content, m.tool_calls_json, m.superseded, r.withheld
             FROM session_messages m JOIN runs r ON r.id = m.run_id
             WHERE r.id = ?1 AND m.seq = ?2",
            params![run, seq],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )?;
        if withheld {
            return Ok((WITHDRAWN.to_owned(), BlockState::Withdrawn));
        }
        let said = match (content.is_empty(), calls) {
            (true, Some(calls)) => calls,
            _ => content,
        };
        let state = if superseded {
            BlockState::Changed
        } else {
            BlockState::Current
        };
        Ok((excerpt(&format!("{role}: {said}")), state))
    }
}
