use super::{
    Database, StorageError, Tx,
    freshness::{Boundary, Redo},
};
use protocol::{EventKind, InvocationId, RepairStep, RepairView, RunId, Spend, StepAction};
use rusqlite::{OptionalExtension, params};

const MAX_STEPS: usize = 40;
const LABEL: usize = 80;
pub(super) const TOKENS: &str = "coalesce(json_extract(i.response_json, '$.usage.input_tokens'),
        json_extract(i.request_json, '$.rejected.input_tokens'), 0)
    + coalesce(json_extract(i.response_json, '$.usage.output_tokens'),
        json_extract(i.request_json, '$.rejected.output_tokens'), 0)";

pub(super) struct Plan {
    steps: Vec<(&'static str, String, StepAction)>,
    kept: (u32, u64),
    dropped: (u32, u64),
}

fn clip(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cut: String = line.chars().take(LABEL).collect();
    if cut.len() < line.len() {
        cut.push('…');
    }
    cut
}

fn cost_of(tx: &Tx<'_>, invocation: &str) -> Result<(u32, u64), StorageError> {
    Ok(tx.query_row(
        &format!(
            "SELECT count(*), coalesce(sum({TOKENS}), 0) FROM model_invocations i
             WHERE i.id = ?1 AND i.status = 'completed'"
        ),
        [invocation],
        |row| Ok((row.get(0)?, row.get::<_, i64>(1)?.unsigned_abs())),
    )?)
}

fn helper_cost(tx: &Tx<'_>, child: &str) -> Result<(u32, u64), StorageError> {
    Ok(tx.query_row(
        &format!(
            "WITH RECURSIVE tree (id) AS (
                 SELECT ?1 UNION ALL SELECT r.id FROM runs r JOIN tree t ON r.parent_run = t.id)
             SELECT count(*), coalesce(sum({TOKENS}), 0)
             FROM tree CROSS JOIN tasks t ON t.run_id = tree.id
             CROSS JOIN attempts a ON a.task_id = t.id
             CROSS JOIN model_invocations i ON i.attempt_id = a.id
             WHERE i.status = 'completed' AND EXISTS (
                 SELECT 1 FROM session_messages m WHERE m.invocation_id = i.id AND m.superseded = 0)"
        ),
        [child],
        |row| Ok((row.get(0)?, row.get::<_, i64>(1)?.unsigned_abs())),
    )?)
}

fn add(total: &mut (u32, u64), more: (u32, u64)) {
    total.0 += more.0;
    total.1 += more.1;
}

impl Plan {
    pub(super) fn of(
        tx: &Tx<'_>,
        run: RunId,
        turn: Option<i64>,
        redone: &[String],
        discarded: Option<InvocationId>,
    ) -> Result<Self, StorageError> {
        let mut plan = Self {
            steps: Vec::new(),
            kept: (0, 0),
            dropped: (0, 0),
        };
        let mut turns = tx.prepare_cached(
            "SELECT m.seq, m.invocation_id FROM session_messages m
             WHERE m.run_id = ?1 AND m.role = 'assistant' AND m.superseded = 0
               AND m.invocation_id IS NOT NULL ORDER BY m.seq",
        )?;
        let turns = turns
            .query_map([run.to_string()], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (number, (seq, invocation)) in turns.into_iter().enumerate() {
            let kept = turn.is_some_and(|boundary| seq <= boundary);
            let side = if kept {
                &mut plan.kept
            } else {
                &mut plan.dropped
            };
            add(side, cost_of(tx, &invocation)?);
            let action = if kept {
                StepAction::Kept
            } else {
                StepAction::Dropped
            };
            plan.steps
                .push(("model", format!("model call {}", number + 1), action));
            let mut operations = tx.prepare_cached(
                "SELECT o.id, o.tool, o.arguments_json,
                     (SELECT r.id FROM runs r WHERE r.parent_operation = o.id),
                     (SELECT a.name || ': ' || r.input FROM runs r
                         JOIN sessions s ON s.id = r.session_id JOIN agents a ON a.id = s.agent_id
                         WHERE r.parent_operation = o.id)
                 FROM tool_operations o WHERE o.invocation_id = ?1 AND o.superseded = 0
                 ORDER BY o.rowid",
            )?;
            let operations = operations
                .query_map([&invocation], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, tool, arguments, child, task) in operations {
                let action = match turn {
                    Some(boundary) if seq < boundary => StepAction::Kept,
                    Some(boundary) if seq == boundary && !redone.contains(&id) => StepAction::Kept,
                    Some(boundary) if seq == boundary => StepAction::Redone,
                    _ => StepAction::Dropped,
                };
                if let Some(child) = child {
                    let side = if action == StepAction::Kept {
                        &mut plan.kept
                    } else {
                        &mut plan.dropped
                    };
                    add(side, helper_cost(tx, &child)?);
                }
                let (kind, label) = match task {
                    Some(task) => ("helper", clip(&format!("@{task}"))),
                    None => ("tool", clip(&format!("{tool} {arguments}"))),
                };
                plan.steps.push((kind, label, action));
            }
        }
        if let Some(invocation) = discarded {
            add(&mut plan.dropped, cost_of(tx, &invocation.to_string())?);
            plan.steps.push((
                "model",
                "the answer it just wrote".to_owned(),
                StepAction::Dropped,
            ));
        }
        plan.steps.truncate(MAX_STEPS);
        Ok(plan)
    }
}

pub(super) fn record(
    tx: &Tx<'_>,
    run: RunId,
    redo: &Redo,
    plan: &Plan,
    generation: u32,
) -> Result<(), StorageError> {
    let changed = serde_json::to_string(&redo.changed)?;
    tx.execute(
        "INSERT INTO repairs (run_id, generation, reason, from_start, changed, kept_calls,
             kept_tokens, dropped_calls, dropped_tokens, recorded_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            run.to_string(),
            generation,
            redo.reason,
            redo.boundary == Boundary::Start,
            changed,
            plan.kept.0,
            plan.kept.1.cast_signed(),
            plan.dropped.0,
            plan.dropped.1.cast_signed(),
            tx.now().0
        ],
    )?;
    let repair = tx.last_insert_rowid();
    let mut insert = tx.prepare_cached("INSERT INTO repair_steps VALUES (?1, ?2, ?3, ?4, ?5)")?;
    for (position, (kind, label, action)) in plan.steps.iter().enumerate() {
        let action = match action {
            StepAction::Kept => "kept",
            StepAction::Redone => "redone",
            StepAction::Dropped => "dropped",
        };
        insert.execute(params![repair, position as i64, kind, label, action])?;
    }
    drop(insert);
    tx.event(EventKind::RunRepaired { run })?;
    Ok(())
}

pub(super) fn set_aside(
    tx: &Tx<'_>,
    run: RunId,
    redo: &Redo,
    operations: &[String],
    discarded: Option<InvocationId>,
    generation: u32,
) -> Result<(), StorageError> {
    let id = run.to_string();
    let kept: (u32, i64) = tx.query_row(
        &format!(
            "SELECT count(*), coalesce(sum({TOKENS}), 0) FROM model_invocations i
             JOIN attempts a ON a.id = i.attempt_id JOIN tasks t ON t.id = a.task_id
             WHERE t.run_id = ?1 AND i.status = 'completed' AND i.id IS NOT ?2"
        ),
        params![id, discarded.map(|invocation| invocation.to_string())],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut plan = Plan {
        steps: Vec::new(),
        kept: (kept.0, kept.1.unsigned_abs()),
        dropped: (0, 0),
    };
    if let Some(invocation) = discarded {
        add(&mut plan.dropped, cost_of(tx, &invocation.to_string())?);
        let answer = "the answer it was about to give".to_owned();
        plan.steps.push(("model", answer, StepAction::Dropped));
    }
    for operation in operations {
        let (tool, arguments, call): (String, String, Option<String>) = tx.query_row(
            "SELECT tool, arguments_json, call_id FROM tool_operations WHERE id = ?1",
            [operation],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let label = clip(&format!("{tool} {arguments}"));
        tx.execute(
            "UPDATE tool_operations SET superseded = 1 WHERE id = ?1",
            [operation],
        )?;
        tx.execute(
            "UPDATE runs SET outdated = 1 WHERE parent_operation = ?1",
            [operation],
        )?;
        tx.execute(
            "UPDATE session_messages SET folded = max(folded, 1), shown = ?4
             WHERE run_id = ?1 AND superseded = 0 AND (tool_call_id = ?2 OR seq =
                 (SELECT delivered FROM runs WHERE parent_operation = ?3))",
            params![
                id,
                call,
                operation,
                format!("[outdated, what it read has changed since: {label}; ask again if needed]")
            ],
        )?;
        plan.steps.push(("tool", label, StepAction::Redone));
    }
    record(tx, run, redo, &plan, generation)?;
    tx.execute(
        "UPDATE runs SET generation = ?2, redo_reason = ?3 WHERE id = ?1",
        params![id, generation, redo.reason],
    )?;
    Ok(())
}

impl Database {
    pub fn repairs(&self, run: RunId) -> Result<Vec<RepairView>, StorageError> {
        let mut statement = self.connection.prepare_cached(
            "SELECT id, generation, reason, from_start, changed, kept_calls, kept_tokens,
                 dropped_calls, dropped_tokens FROM repairs WHERE run_id = ?1 ORDER BY id",
        )?;
        let rows = statement
            .query_map([run.to_string()], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, u32>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, u32>(5)?,
                    row.get::<_, i64>(6)?,
                    row.get::<_, u32>(7)?,
                    row.get::<_, i64>(8)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let mut steps = self.connection.prepare_cached(
            "SELECT kind, label, action FROM repair_steps WHERE repair_id = ?1 ORDER BY position",
        )?;
        let mut views = Vec::new();
        for (
            id,
            generation,
            reason,
            from_start,
            changed,
            kept_calls,
            kept,
            dropped_calls,
            dropped,
        ) in rows
        {
            let listed = steps
                .query_map([id], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let steps = listed
                .into_iter()
                .map(|(kind, label, action)| {
                    let action = match action.as_str() {
                        "kept" => StepAction::Kept,
                        "redone" => StepAction::Redone,
                        _ => StepAction::Dropped,
                    };
                    RepairStep {
                        kind,
                        label,
                        action,
                    }
                })
                .collect();
            let changed: Vec<String> = serde_json::from_str(&changed)?;
            views.push(RepairView {
                generation,
                reason,
                from_start,
                changed: changed
                    .iter()
                    .map(|change| self.described(change))
                    .collect::<Result<_, _>>()?,
                kept_calls,
                kept_tokens: kept.unsigned_abs(),
                dropped_calls,
                dropped_tokens: dropped.unsigned_abs(),
                steps,
            });
        }
        Ok(views)
    }

    pub fn spend(&self, run: RunId) -> Result<Spend, StorageError> {
        let (calls, tokens, kept_calls, kept_tokens, unreported): (u32, i64, u32, i64, u32) =
            self.connection.query_row(
                &format!(
                    "WITH RECURSIVE everything (id, live) AS (
                         SELECT ?1, 1
                         UNION ALL
                         SELECT r.id, e.live AND EXISTS (
                             SELECT 1 FROM tool_operations o
                             WHERE o.id = r.parent_operation AND o.superseded = 0
                               AND (o.invocation_id IS NULL OR EXISTS (
                                   SELECT 1 FROM session_messages m
                                   WHERE m.invocation_id = o.invocation_id
                                     AND m.superseded = 0)))
                         FROM runs r JOIN everything e ON r.parent_run = e.id)
                     SELECT count(*), coalesce(sum({TOKENS}), 0),
                         coalesce(sum(e.live AND EXISTS (
                             SELECT 1 FROM session_messages m
                             WHERE m.invocation_id = i.id AND m.superseded = 0)), 0),
                         coalesce(sum(CASE WHEN e.live AND EXISTS (
                             SELECT 1 FROM session_messages m
                             WHERE m.invocation_id = i.id AND m.superseded = 0)
                             THEN {TOKENS} ELSE 0 END), 0),
                         coalesce(sum({TOKENS} = 0), 0)
                     FROM everything e CROSS JOIN tasks t ON t.run_id = e.id
                     CROSS JOIN attempts a ON a.task_id = t.id
                     CROSS JOIN model_invocations i ON i.attempt_id = a.id
                     WHERE i.status IN ('completed', 'failed', 'interrupted')"
                ),
                [run.to_string()],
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
        Ok(Spend {
            unreported_calls: unreported,
            model_calls: calls,
            tokens: tokens.unsigned_abs(),
            wasted_calls: calls.saturating_sub(kept_calls),
            wasted_tokens: tokens.saturating_sub(kept_tokens).unsigned_abs(),
        })
    }

    fn described(&self, change: &str) -> Result<String, StorageError> {
        let Some(id) = change.strip_prefix("mem:") else {
            return Ok("a file it read".to_owned());
        };
        let found: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT content, status FROM memories WHERE id = ?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        Ok(match found {
            Some((_, status)) if status == "forgotten" => "(forgotten since)".to_owned(),
            Some((content, _)) => clip(&content),
            None => "(unknown note)".to_owned(),
        })
    }
}
