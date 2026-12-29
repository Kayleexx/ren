use super::{
    Database, StorageError, Tx,
    execution::run_status,
    memory::{ids, vanish},
    policy::enforce_in,
    runs::is_terminal,
};
use protocol::{ErrorKind, EventKind, RunId};
use rusqlite::Connection;

const TREE: &str = "WITH RECURSIVE tree (id) AS (SELECT ?1
     UNION SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
     SELECT id FROM tree";

const REWRITTEN: &str = "SELECT r.seq FROM memory_revisions r
     JOIN evidence e ON e.memory_id = r.memory_id AND e.revision = r.revision
     JOIN memories m ON m.id = r.memory_id
     WHERE e.run_id IN (SELECT value FROM json_each(?1)) AND r.revision < m.revision
         AND r.author != 'user'";

const OPERATIONS: &str = "SELECT o.id FROM tool_operations o JOIN tasks t ON t.id = o.task_id
     WHERE t.run_id IN (SELECT value FROM json_each(?1))";

const CALLS: &str = "SELECT i.id FROM model_invocations i
     JOIN attempts a ON a.id = i.attempt_id JOIN tasks t ON t.id = a.task_id
     WHERE t.run_id IN (SELECT value FROM json_each(?1))";

fn statements() -> Vec<String> {
    let gone = "IN (SELECT value FROM json_each(?1))";
    let mut all: Vec<String> = [
        "knowledge_observations",
        "knowledge_pending",
        "knowledge_annotations",
    ]
    .into_iter()
    .map(|table| format!("DELETE FROM {table} WHERE seq IN ({REWRITTEN})"))
    .collect();
    all.push(format!(
        "DELETE FROM memory_text WHERE rowid IN ({REWRITTEN})"
    ));
    all.push(format!(
        "UPDATE memory_revisions SET content = '', topics = '' WHERE seq IN ({REWRITTEN})"
    ));
    all.push(format!(
        "UPDATE evidence SET run_id = NULL, quote = NULL, source = 'a deleted task'
         WHERE run_id {gone}"
    ));
    all.push(format!(
        "UPDATE decisions SET basis = 'agent', quote = NULL, source = NULL
         WHERE basis = 'user' AND source {gone}"
    ));
    all.push(format!(
        "DELETE FROM learned_connections WHERE EXISTS (SELECT 1 FROM session_messages m
             WHERE m.session_id = source_session AND m.seq = source_seq AND m.run_id {gone})"
    ));
    all.push(format!(
        "DELETE FROM context_blocks WHERE invocation_id IN ({CALLS})"
    ));
    all.push(format!(
        "DELETE FROM repair_steps WHERE repair_id IN (SELECT id FROM repairs WHERE run_id {gone})"
    ));
    all.push(format!(
        "DELETE FROM knowledge_history WHERE run_id {gone} OR source_run {gone}"
    ));
    all.extend(
        [
            "session_messages",
            "unfinished_replies",
            "edits",
            "approvals",
            "repairs",
            "run_dependencies",
            "knowledge_reads",
            "objectives",
            "kept",
            "auto_redos",
            "task_checks",
            "draft_runs",
            "decisions",
            "proofs",
            "seen_files",
            "clashes",
        ]
        .map(|table| format!("DELETE FROM {table} WHERE run_id {gone}")),
    );
    all.push(format!(
        "DELETE FROM mailbox_messages WHERE json_extract(body_json, '$.run_requested') {gone}"
    ));
    all.push(format!(
        "UPDATE runs SET continues = NULL WHERE continues {gone}"
    ));
    all.push(format!(
        "UPDATE runs SET parent_operation = NULL WHERE id {gone}"
    ));
    all.push(format!(
        "DELETE FROM tool_operations WHERE id IN ({OPERATIONS})"
    ));
    all.push(format!(
        "DELETE FROM model_invocations WHERE id IN ({CALLS})"
    ));
    all.push(format!(
        "DELETE FROM attempts WHERE task_id IN (SELECT id FROM tasks WHERE run_id {gone})"
    ));
    all.push(format!("DELETE FROM tasks WHERE run_id {gone}"));
    all.push(format!(
        "UPDATE sessions SET title = NULL
         WHERE id IN (SELECT session_id FROM runs WHERE id {gone})
             AND NOT EXISTS (SELECT 1 FROM runs r
                 WHERE r.session_id = sessions.id AND r.id NOT {gone})"
    ));
    all.push(format!("DELETE FROM runs WHERE id {gone}"));
    all.push(
        "DELETE FROM drafts WHERE state NOT IN ('applying', 'undoing')
             AND NOT EXISTS (SELECT 1 FROM draft_runs r WHERE r.draft_id = drafts.id)"
            .to_owned(),
    );
    all.push(
        "UPDATE learn_jobs SET
             upto_seq = min(upto_seq, (SELECT coalesce(max(seq), 0) FROM session_messages m
                 WHERE m.session_id = learn_jobs.session_id)),
             done_seq = min(done_seq, (SELECT coalesce(max(seq), 0) FROM session_messages m
                 WHERE m.session_id = learn_jobs.session_id))"
            .to_owned(),
    );
    all
}

pub(super) fn erase_runs(connection: &Connection, runs: &[String]) -> Result<(), rusqlite::Error> {
    if runs.is_empty() {
        return Ok(());
    }
    let list = serde_json::json!(runs).to_string();
    for text in statements() {
        let mut statement = connection.prepare(&text)?;
        match statement.parameter_count() {
            0 => statement.execute([])?,
            _ => statement.execute([&list])?,
        };
    }
    Ok(())
}

fn only_from(tx: &Tx<'_>, list: &str) -> Result<Vec<String>, StorageError> {
    ids(
        tx,
        "SELECT DISTINCT m.id FROM memories m JOIN evidence e ON e.memory_id = m.id
         WHERE e.run_id IN (SELECT value FROM json_each(?1)) AND m.status != 'forgotten'
             AND (m.status = 'proposed' OR NOT EXISTS (SELECT 1 FROM memory_revisions r
                 WHERE r.memory_id = m.id AND r.author = 'user'))
             AND NOT EXISTS (SELECT 1 FROM evidence o WHERE o.memory_id = m.id
                 AND o.run_id IS NOT NULL
                 AND o.run_id NOT IN (SELECT value FROM json_each(?1)))",
        list,
    )
}

impl Database {
    pub(super) fn scrub<T>(
        &mut self,
        change: impl FnOnce(&Tx<'_>) -> Result<T, StorageError>,
    ) -> Result<T, StorageError> {
        self.connection.pragma_update(None, "secure_delete", true)?;
        let changed = self.write(|tx| {
            tx.execute(
                "INSERT INTO memory_text (memory_text, rank) VALUES ('secure-delete', 1)",
                [],
            )?;
            let changed = change(tx)?;
            tx.execute("INSERT OR IGNORE INTO deleted_runs VALUES ('backups')", [])?;
            Ok(changed)
        });
        self.connection
            .pragma_update(None, "secure_delete", false)?;
        changed
    }

    pub fn delete_task(&mut self, run: RunId) -> Result<u32, StorageError> {
        let refuse = |reason: &str| StorageError::rejected(ErrorKind::InvalidInput, reason);
        self.scrub(|tx| {
            let root = run.to_string();
            let (helping, busy): (bool, bool) = tx.query_row(
                "SELECT r.parent_run IS NOT NULL, EXISTS (SELECT 1 FROM runs o
                     WHERE o.session_id = r.session_id AND o.id != r.id
                         AND o.status IN ('queued', 'running', 'waiting'))
                 FROM runs r WHERE r.id = ?1",
                [&root],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            if helping {
                return Err(refuse("delete the task that asked for this one instead"));
            }
            if !is_terminal(run_status(tx, run)?) {
                return Err(refuse("stop this task before you delete it"));
            }
            if busy {
                return Err(refuse(
                    "another task in this chat is still open; delete this one when it ends",
                ));
            }
            let runs = ids(tx, TREE, &root)?;
            let list = serde_json::json!(runs).to_string();
            let mut affected = Vec::new();
            let notes = only_from(tx, &list)?;
            for note in &notes {
                affected.extend(vanish(tx, note)?);
            }
            erase_runs(tx, &runs)?;
            for affected in affected {
                enforce_in(tx, affected)?;
            }
            tx.event(EventKind::RunDeleted { run })?;
            Ok(u32::try_from(notes.len()).unwrap_or(u32::MAX))
        })
    }
}
