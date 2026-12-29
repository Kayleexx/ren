use super::{
    Database, Drafted, Execution, StorageError, Tx,
    edits::ABOVE,
    execution::{owned, settle_tool},
    parse_id, recall,
    repair::TOKENS,
    trust,
};
use crate::check::Ran;
use protocol::{Basis, Cost, Mark, ModelSettings, OperationId, ReceiptItem, RunId};
use rusqlite::{Connection, OptionalExtension, params};

const MOST: i64 = 20;
const LONG: usize = 300;
const QUOTED: usize = 3;

pub(crate) struct Choice {
    pub choice: String,
    pub skipped: bool,
    pub instead_of: String,
    pub why: String,
    pub unclear: bool,
    pub quote: Option<String>,
    pub files: Vec<Named>,
}

pub(crate) struct Named {
    pub path: String,
    pub covers: bool,
    pub hash: Option<String>,
}

pub(crate) struct Proof {
    pub unkept: Option<String>,
    pub command: String,
    pub code: Option<i32>,
    pub ran_on: String,
    pub changed: usize,
    pub project_mark: u64,
    pub unlimited: bool,
}

pub(crate) struct Closing {
    pub request: String,
    pub files: Vec<Drafted>,
    pub noted: Vec<String>,
}

struct Ground {
    name: &'static str,
    quote: Option<String>,
    source: Option<String>,
}

fn short(text: &str) -> String {
    text.trim().chars().take(LONG).collect()
}

fn says(text: &str, quote: &str) -> bool {
    trust::plain(text).contains(quote)
}

fn basis(
    tx: &Tx<'_>,
    run: RunId,
    root: &str,
    quote: Option<&str>,
    rule_files: &[(&str, String)],
) -> Result<Ground, StorageError> {
    let agent = Ground {
        name: "agent",
        quote: None,
        source: None,
    };
    let Some(quote) = quote else {
        return Ok(agent);
    };
    let wanted = trust::plain(quote);
    if wanted.split_whitespace().count() < QUOTED {
        return Ok(agent);
    }
    let typed = tx
        .prepare_cached(
            "SELECT id, input FROM runs WHERE session_id = (SELECT session_id FROM runs WHERE id = ?1)
                 AND parent_run IS NULL AND withheld = 0
                 AND id NOT IN (SELECT run_id FROM auto_redos) ORDER BY rowid DESC",
        )?
        .query_map([root], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if let Some((id, _)) = typed.into_iter().find(|(_, input)| says(input, &wanted)) {
        return Ok(Ground {
            name: "user",
            quote: Some(short(quote)),
            source: Some(id),
        });
    }
    let saved = recall::rules_for(tx, run)?;
    if let Some((id, _)) = saved.into_iter().find(|(_, text)| says(text, &wanted)) {
        return Ok(Ground {
            name: "rule",
            quote: None,
            source: Some(id),
        });
    }
    let file = rule_files.iter().find(|(_, text)| says(text, &wanted));
    Ok(file.map_or(agent, |(name, _)| Ground {
        name: "rule",
        quote: Some(short(quote)),
        source: Some((*name).to_owned()),
    }))
}

impl Database {
    pub(crate) fn note_decisions(
        &mut self,
        execution: &Execution,
        operation: OperationId,
        call_id: &str,
        choices: &[Choice],
        rule_files: &[(&str, String)],
    ) -> Result<bool, StorageError> {
        self.write(|tx| {
            owned(tx, execution)?;
            let root: String = tx.query_row(
                &format!("{ABOVE} SELECT id FROM above WHERE parent IS NULL"),
                [execution.run.to_string()],
                |row| row.get(0),
            )?;
            let mut held = tx
                .prepare_cached(
                    "WITH RECURSIVE tree (id) AS (SELECT ?1
                         UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                     SELECT d.choice FROM decisions d JOIN tree t ON t.id = d.run_id",
                )?
                .query_map([&root], |row| row.get::<_, String>(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let room = usize::try_from(MOST)
                .unwrap_or(0)
                .saturating_sub(held.len());
            let new: Vec<&Choice> = choices
                .iter()
                .filter(|choice| {
                    let text = short(&choice.choice);
                    let repeated = held.iter().any(|one| one.eq_ignore_ascii_case(&text));
                    held.push(text);
                    !repeated
                })
                .collect();
            for (place, choice) in new.iter().take(room).enumerate() {
                let basis = basis(
                    tx,
                    execution.run,
                    &root,
                    choice.quote.as_deref(),
                    rule_files,
                )?;
                tx.execute(
                    "INSERT INTO decisions (operation_id, place, run_id, kind, choice,
                         alternatives, reason, unclear, basis, quote, source)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                    params![
                        operation.to_string(),
                        place as i64,
                        execution.run.to_string(),
                        if choice.skipped { "skipped" } else { "decided" },
                        short(&choice.choice),
                        short(&choice.instead_of),
                        short(&choice.why),
                        choice.unclear,
                        basis.name,
                        basis.quote,
                        basis.source,
                    ],
                )?;
                for file in &choice.files {
                    tx.execute(
                        "INSERT OR IGNORE INTO decision_files
                             (operation_id, place, path, covers, hash)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            operation.to_string(),
                            place as i64,
                            file.path,
                            file.covers,
                            file.hash
                        ],
                    )?;
                }
            }
            let noted = new.len().min(room);
            let said = match noted {
                0 if new.is_empty() => "already noted; carry on".to_owned(),
                0 => "error: enough choices are noted for this task; carry on".to_owned(),
                _ => format!("noted {noted}"),
            };
            let fine = noted > 0 || new.is_empty();
            settle_tool(tx, execution, operation, call_id, fine, &said)?;
            Ok(fine)
        })
    }

    pub(crate) fn closing_question(
        &self,
        execution: &Execution,
    ) -> Result<Option<Closing>, StorageError> {
        let run = execution.run.to_string();
        let request: Option<String> = self
            .connection
            .query_row(
                "SELECT input FROM runs WHERE id = ?1 AND parent_run IS NULL",
                [&run],
                |row| row.get(0),
            )
            .optional()?;
        let (Some(request), Some(draft)) = (request, self.draft_of(execution.run)?) else {
            return Ok(None);
        };
        let files = self.draft_files(&draft.id)?;
        let noted = self
            .connection
            .prepare_cached(&format!(
                "{TREE} SELECT d.choice FROM decisions d JOIN t ON t.id = d.run_id
                 JOIN tool_operations o ON o.id = d.operation_id WHERE o.superseded = 0"
            ))?
            .query_map([&run], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok((!files.is_empty()).then_some(Closing {
            request,
            files,
            noted,
        }))
    }

    pub fn root_run(&mut self, run: RunId) -> Result<RunId, StorageError> {
        self.write(|tx| {
            let root: String = tx.query_row(
                &format!("{ABOVE} SELECT id FROM above WHERE parent IS NULL"),
                [run.to_string()],
                |row| row.get(0),
            )?;
            parse_id(root)
        })
    }
}

const TREE: &str = "WITH RECURSIVE t (id) AS (
         SELECT run_id FROM draft_runs
         WHERE draft_id = (SELECT draft_id FROM draft_runs WHERE run_id = ?1)
         UNION SELECT r.id FROM runs r JOIN t ON r.parent_run = t.id)";

pub(crate) struct Command {
    pub command: String,
    pub passed: bool,
    pub ran_on: String,
    pub changed: u32,
    pub project_mark: String,
    pub unkept: Option<String>,
    pub unlimited: bool,
    pub last: bool,
}

pub(crate) struct Recorded {
    pub left: Vec<String>,
    pub unlimited: bool,
    pub items: Vec<ReceiptItem>,
    pub noted: bool,
    pub commands: Vec<Command>,
    pub check: Option<Ran>,
    pub downloaded: bool,
    pub helper_failed: bool,
    pub helper_wrote: bool,
    pub cost: Cost,
    pub models: Vec<(ModelSettings, u64, u64)>,
    pub unreported: bool,
}

fn noted(connection: &Connection, run: &str) -> Result<Vec<ReceiptItem>, StorageError> {
    let mut statement = connection.prepare_cached(&format!(
        "{TREE} SELECT d.operation_id, d.place, d.kind, d.choice, d.alternatives, d.reason,
             d.unclear, d.basis, d.quote, d.source
         FROM decisions d JOIN t ON t.id = d.run_id
         JOIN tool_operations o ON o.id = d.operation_id
         WHERE o.superseded = 0 ORDER BY d.rowid"
    ))?;
    let mut files = connection.prepare_cached(
        "SELECT path, covers FROM decision_files
         WHERE operation_id = ?1 AND place = ?2 ORDER BY path",
    )?;
    let mut rows = statement.query([run])?;
    let mut items = Vec::new();
    while let Some(row) = rows.next()? {
        let (operation, place): (String, i64) = (row.get(0)?, row.get(1)?);
        let kind: String = row.get(2)?;
        let (instead, why): (String, String) = (row.get(4)?, row.get(5)?);
        let basis = match row.get::<_, String>(7)?.as_str() {
            "user" => Basis::You,
            "rule" => Basis::Rule,
            _ => Basis::Agent,
        };
        let quote: Option<String> = row.get(8)?;
        let source = match (&quote, basis) {
            (Some(_), Basis::Rule) => row.get(9)?,
            _ => None,
        };
        let mut details = Vec::new();
        if !instead.is_empty() {
            details.push(format!("instead of {instead}"));
        }
        if !why.is_empty() {
            details.push(format!("why: {why}"));
        }
        let named = files
            .query_map(params![operation, place], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (label, covers) in [("covers", true), ("relied on", false)] {
            let paths: Vec<&str> = named
                .iter()
                .filter(|(_, of)| *of == covers)
                .map(|(path, _)| path.as_str())
                .collect();
            if !paths.is_empty() {
                details.push(format!("{label}: {}", paths.join(", ")));
            }
        }
        items.push(ReceiptItem {
            mark: row.get::<_, bool>(6)?.then_some(Mark::Unclear),
            skipped: kind == "skipped",
            text: row.get(3)?,
            details,
            basis,
            quote,
            source,
        });
    }
    Ok(items)
}

impl Database {
    pub(crate) fn receipt(&self, run: RunId) -> Result<Recorded, StorageError> {
        let connection = &self.connection;
        let run = run.to_string();
        let items = noted(connection, &run)?;
        let mut statement = connection.prepare_cached(&format!(
            "{TREE} SELECT p.command, p.code, p.ran_on, p.changed, p.project_mark, p.unkept,
                 p.unlimited,
                 NOT EXISTS (SELECT 1 FROM edits e JOIN t later ON later.id = e.run_id
                     WHERE e.operation_id != p.operation_id AND e.rowid >
                         (SELECT max(own.rowid) FROM edits own
                          WHERE own.operation_id = p.operation_id))
             FROM proofs p JOIN t ON t.id = p.run_id
             JOIN tool_operations o ON o.id = p.operation_id
             WHERE o.superseded = 0 ORDER BY p.rowid"
        ))?;
        let mut commands: Vec<Command> = Vec::new();
        let mut unlimited = false;
        let mut rows = statement.query([&run])?;
        while let Some(row) = rows.next()? {
            let command = Command {
                command: row.get(0)?,
                passed: row.get::<_, Option<i32>>(1)? == Some(0),
                ran_on: row.get(2)?,
                changed: row.get(3)?,
                project_mark: row.get(4)?,
                unkept: row.get(5)?,
                unlimited: row.get(6)?,
                last: row.get(7)?,
            };
            unlimited |= command.unlimited;
            commands.retain(|earlier| earlier.command != command.command);
            commands.push(command);
        }
        let check: Option<String> = connection
            .query_row(
                &format!(
                    "{TREE} SELECT c.ran_json FROM task_checks c JOIN t ON t.id = c.run_id
                     WHERE c.place > 0 AND c.view_json IS NOT NULL ORDER BY c.rowid DESC LIMIT 1"
                ),
                [&run],
                |row| row.get(0),
            )
            .optional()?;
        let (downloaded, helper_failed, helper_wrote, seconds): (bool, bool, bool, i64) =
            connection.query_row(
                &format!(
                    "{TREE} SELECT
                     EXISTS (SELECT 1 FROM tool_operations o
                         JOIN tasks k ON k.id = o.task_id JOIN t ON t.id = k.run_id
                         WHERE o.tool = 'run_command' AND o.superseded = 0
                             AND o.status = 'succeeded'
                             AND json_extract(o.arguments_json, '$.packages') IN (1, 'true')
                             AND NOT EXISTS
                                 (SELECT 1 FROM approvals a WHERE a.operation_id = o.id)),
                     EXISTS (SELECT 1 FROM runs r JOIN t ON t.id = r.id
                         WHERE r.parent_run IS NOT NULL AND r.status = 'failed'),
                     EXISTS (SELECT 1 FROM edits e JOIN t ON t.id = e.run_id
                         JOIN runs r ON r.id = t.id JOIN runs p ON p.id = r.parent_run
                         WHERE p.asked = 0 AND e.state = 'written'),
                     (SELECT coalesce(sum(max(0, coalesce((SELECT max(m.created_at)
                             FROM session_messages m WHERE m.run_id = r.id), r.created_at)
                         - r.created_at)), 0) / 1000
                         FROM runs r JOIN t ON t.id = r.id WHERE r.parent_run IS NULL)"
                ),
                [&run],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )?;
        let mut statement = connection.prepare_cached(&format!(
            "{TREE} SELECT json_extract(r.config_json, '$.model'), count(*),
                 sum({TOKENS}),
                 sum(CASE WHEN {TOKENS} = 0
                     THEN coalesce(json_extract(i.request_json, '$.used'), 0) ELSE 0 END),
                 sum(coalesce(json_extract(i.response_json, '$.usage.cached_input_tokens'), 0)),
                 sum(coalesce(json_extract(i.response_json, '$.usage.output_tokens'),
                     json_extract(i.request_json, '$.rejected.output_tokens'), 0)),
                 sum({TOKENS} = 0)
             FROM t JOIN runs r ON r.id = t.id JOIN tasks k ON k.run_id = r.id
             JOIN attempts a ON a.task_id = k.id
             JOIN model_invocations i ON i.attempt_id = a.id
             WHERE i.status IN ('completed', 'failed', 'interrupted') GROUP BY 1"
        ))?;
        let mut cost = Cost {
            seconds: seconds.unsigned_abs(),
            ..Cost::default()
        };
        let mut models = Vec::new();
        let mut unreported = false;
        let mut rows = statement.query([&run])?;
        while let Some(row) = rows.next()? {
            let number = |at| row.get::<_, i64>(at).map(i64::unsigned_abs);
            let (calls, tokens, output) = (number(1)?, number(2)?, number(5)?);
            cost.calls = cost
                .calls
                .saturating_add(u32::try_from(calls).unwrap_or(u32::MAX));
            cost.reported += tokens;
            cost.estimated += number(3)?;
            cost.cached += number(4)?;
            unreported |= number(6)? > 0;
            if let Some(model) = row.get::<_, Option<String>>(0)? {
                let model = serde_json::from_str(&model)?;
                models.push((model, tokens.saturating_sub(output), output));
            }
        }
        let mut statement = connection.prepare_cached(&format!(
            "{TREE} SELECT e.path FROM edits e JOIN t ON t.id = e.run_id
             JOIN tool_operations o ON o.id = e.operation_id
             WHERE o.superseded = 0
             GROUP BY e.path HAVING sum(o.tool != 'run_command') = 0"
        ))?;
        let left = statement
            .query_map([&run], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        Ok(Recorded {
            left,
            unlimited,
            noted: !items.is_empty(),
            items,
            commands,
            check: check.map(|json| serde_json::from_str(&json)).transpose()?,
            downloaded,
            helper_failed,
            helper_wrote,
            cost,
            models,
            unreported,
        })
    }
}

pub(super) fn prove(
    tx: &Tx<'_>,
    run: RunId,
    operation: OperationId,
    proof: &Proof,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO proofs
             (operation_id, run_id, command, code, ran_on, changed, project_mark, unkept,
             unlimited)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            operation.to_string(),
            run.to_string(),
            short(&proof.command),
            proof.code,
            proof.ran_on,
            proof.changed as i64,
            format!("{:016x}", proof.project_mark),
            proof.unkept,
            proof.unlimited,
        ],
    )?;
    Ok(())
}
