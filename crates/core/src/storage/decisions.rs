use super::{
    Database, Execution, StorageError, Tx,
    edits::ABOVE,
    execution::{owned, settle_tool},
    parse_id, recall, trust,
};
use protocol::{OperationId, RunId};
use rusqlite::params;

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
    pub command: String,
    pub code: Option<i32>,
    pub ran_on: String,
    pub changed: usize,
    pub project_mark: u64,
}

struct Basis {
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
) -> Result<Basis, StorageError> {
    let agent = Basis {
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
        return Ok(Basis {
            name: "user",
            quote: Some(short(quote)),
            source: Some(id),
        });
    }
    let saved = recall::rules_for(tx, run)?;
    if let Some((id, _)) = saved.into_iter().find(|(_, text)| says(text, &wanted)) {
        return Ok(Basis {
            name: "rule",
            quote: None,
            source: Some(id),
        });
    }
    let file = rule_files.iter().find(|(_, text)| says(text, &wanted));
    Ok(file.map_or(agent, |(name, _)| Basis {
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
            let held: i64 = tx.query_row(
                "WITH RECURSIVE tree (id) AS (SELECT ?1
                     UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
                 SELECT count(*) FROM decisions d JOIN tree t ON t.id = d.run_id",
                [&root],
                |row| row.get(0),
            )?;
            let room = usize::try_from(MOST - held).unwrap_or(0);
            for (place, choice) in choices.iter().take(room).enumerate() {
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
            let noted = choices.len().min(room);
            let said = match noted {
                0 => "error: enough choices are noted for this task; carry on".to_owned(),
                _ => format!("noted {noted}"),
            };
            settle_tool(tx, execution, operation, call_id, noted > 0, &said)?;
            Ok(noted > 0)
        })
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

pub(super) fn prove(
    tx: &Tx<'_>,
    run: RunId,
    operation: OperationId,
    proof: &Proof,
) -> Result<(), StorageError> {
    tx.execute(
        "INSERT INTO proofs
             (operation_id, run_id, command, code, ran_on, changed, project_mark)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            operation.to_string(),
            run.to_string(),
            short(&proof.command),
            proof.code,
            proof.ran_on,
            proof.changed as i64,
            format!("{:016x}", proof.project_mark),
        ],
    )?;
    Ok(())
}
