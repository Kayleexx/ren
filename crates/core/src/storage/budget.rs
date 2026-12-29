use super::{StorageError, Tx};
use protocol::RunId;
use rusqlite::{OptionalExtension, params};

pub(super) const ORDINARY_TOKENS: u64 = 400_000;
pub(super) const ORDINARY_ACTIVE_MS: i64 = 20 * 60 * 1000;
const ANSWER_TOKENS: u64 = ORDINARY_TOKENS / 8;
const ANSWER_MS: i64 = ORDINARY_ACTIVE_MS / 8;

const SPEND: &str = "CASE WHEN i.reserved > 0 THEN i.reserved ELSE CASE i.status
    WHEN 'completed' THEN CASE
        WHEN coalesce(json_extract(i.response_json, '$.usage.unreported'), 0)
            OR coalesce(json_extract(i.response_json, '$.usage.input_tokens'), 0) = 0
        THEN max(length(i.response_json) / 4 + (SELECT coalesce(sum(b.tokens), 0)
            FROM context_blocks b WHERE b.invocation_id = i.id), 1)
        ELSE json_extract(i.response_json, '$.usage.input_tokens')
            + coalesce(json_extract(i.response_json, '$.usage.output_tokens'), 0) END
    WHEN 'failed' THEN coalesce(json_extract(i.request_json, '$.rejected.input_tokens')
        + coalesce(json_extract(i.request_json, '$.rejected.output_tokens'), 0), i.reserved)
    ELSE i.reserved END END";

pub(super) fn charge(tx: &Tx<'_>, invocation: &str) -> Result<(), StorageError> {
    tx.execute(
        &format!(
            "UPDATE model_invocations SET reserved = (SELECT max({SPEND}, 0) FROM
                 (SELECT id, status, response_json, request_json, 0 AS reserved
                  FROM model_invocations WHERE id = ?1) i) WHERE id = ?1"
        ),
        [invocation],
    )?;
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Limits {
    pub tokens: u64,
    pub calls: Option<u64>,
    pub active_ms: i64,
    pub deadline_at: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Spent {
    pub tokens: u64,
    pub uncertain_tokens: u64,
    pub calls: u64,
    pub active_ms: i64,
    pub worker_ms: i64,
    pub wall_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    Tokens,
    Calls,
    Time,
    Deadline,
    Stalled,
    Unavailable,
}

impl Limit {
    pub(super) const fn reason(self) -> &'static str {
        match self {
            Self::Tokens => "stopped: the task used its token budget",
            Self::Calls => "stopped: the task used its model call budget",
            Self::Time => "stopped: the task used its time budget",
            Self::Deadline => "stopped: the deadline passed",
            Self::Unavailable => "stopped: the model server stayed unavailable",
            Self::Stalled => "stopped: no new information in the last steps",
        }
    }

    pub(super) const fn stop(self) -> &'static str {
        match self {
            Self::Deadline => "deadline",
            Self::Stalled => "stalled",
            Self::Unavailable => "unavailable",
            Self::Tokens | Self::Calls | Self::Time => "budget",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Objective(RunId),
    Tree(RunId),
}

impl Scope {
    pub(super) const fn root(self) -> RunId {
        match self {
            Self::Objective(run) | Self::Tree(run) => run,
        }
    }
}

pub(super) fn stopped(tx: &Tx<'_>, run: RunId) -> Result<Option<String>, StorageError> {
    let root = root_of(tx, run)?;
    Ok(tx
        .query_row(
            "SELECT stop FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| row.get::<_, Option<String>>(0),
        )
        .optional()?
        .flatten())
}

pub(super) fn stop(tx: &Tx<'_>, root: RunId, why: &str) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE objectives SET stop = ?2 WHERE run_id = ?1 AND stop IS NULL",
        params![root.to_string(), why],
    )?;
    tx.event(protocol::EventKind::RunWaiting { run: root })?;
    Ok(())
}

pub(super) fn root_of(tx: &Tx<'_>, run: RunId) -> Result<RunId, StorageError> {
    let root: String = tx.query_row(
        "WITH RECURSIVE up (id, parent) AS (
             SELECT id, parent_run FROM runs WHERE id = ?1
             UNION ALL SELECT r.id, r.parent_run FROM runs r JOIN up ON r.id = up.parent)
         SELECT id FROM up WHERE parent IS NULL",
        [run.to_string()],
        |row| row.get(0),
    )?;
    super::parse_id(root)
}

pub(super) fn scope(tx: &Tx<'_>, run: RunId) -> Result<Scope, StorageError> {
    let root = root_of(tx, run)?;
    let objective: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM objectives WHERE run_id = ?1)",
        [root.to_string()],
        |row| row.get(0),
    )?;
    Ok(if objective {
        Scope::Objective(root)
    } else {
        Scope::Tree(root)
    })
}

pub(super) fn limits(tx: &Tx<'_>, scope: Scope) -> Result<Limits, StorageError> {
    let ordinary = Limits {
        tokens: ORDINARY_TOKENS,
        calls: None,
        active_ms: ORDINARY_ACTIVE_MS,
        deadline_at: None,
    };
    let Scope::Objective(root) = scope else {
        return Ok(ordinary);
    };
    let row: Option<(i64, Option<i64>, i64, Option<i64>)> = tx
        .query_row(
            "SELECT tokens, calls, active_ms, deadline_at FROM objectives WHERE run_id = ?1",
            [root.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    Ok(
        row.map_or(ordinary, |(tokens, calls, active_ms, deadline_at)| Limits {
            tokens: tokens.unsigned_abs(),
            calls: calls.map(i64::unsigned_abs),
            active_ms,
            deadline_at,
        }),
    )
}

fn allowed(tx: &Tx<'_>, scope: Scope, run: RunId) -> Result<Limits, StorageError> {
    let mut limits = limits(tx, scope)?;
    if let Scope::Tree(root) = scope
        && run != root
    {
        limits.tokens = limits.tokens.saturating_sub(ANSWER_TOKENS);
        limits.active_ms -= ANSWER_MS;
    }
    Ok(limits)
}

pub(super) fn closing(tx: &Tx<'_>, run: RunId) -> Result<bool, StorageError> {
    let scope = scope(tx, run)?;
    if matches!(scope, Scope::Objective(_)) {
        return Ok(false);
    }
    let limits = allowed(tx, scope, run)?;
    let spent = spent(tx, scope)?;
    Ok(spent.tokens >= limits.tokens.saturating_sub(ANSWER_TOKENS)
        || spent.active_ms >= limits.active_ms - ANSWER_MS)
}

pub(super) fn spent(tx: &Tx<'_>, scope: Scope) -> Result<Spent, StorageError> {
    let scoped = "WITH RECURSIVE scoped (id) AS (SELECT ?1
         UNION ALL SELECT r.id FROM runs r JOIN scoped s ON r.parent_run = s.id)";
    let root = scope.root().to_string();
    let from = "FROM scoped CROSS JOIN tasks t ON t.run_id = scoped.id
             CROSS JOIN attempts a ON a.task_id = t.id
             CROSS JOIN model_invocations i ON i.attempt_id = a.id";
    let mut totals = tx.prepare_cached(&format!(
        "{scoped} SELECT coalesce(sum(i.reserved), 0), coalesce(sum(CASE
             WHEN i.status = 'interrupted' THEN i.reserved ELSE 0 END), 0),
             coalesce(sum(i.status != 'failed' OR i.reserved > 0), 0),
             coalesce(sum(i.reserved = 0), 0), coalesce(sum(i.status = 'failed'), 0) {from}"
    ))?;
    let (mut tokens, mut uncertain, calls, unpriced, failed): (i64, i64, i64, i64, i64) = totals
        .query_row([&root], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?;
    if unpriced > 0 {
        tokens += tx.query_row(
            &format!("{scoped} SELECT coalesce(sum({SPEND}), 0) {from} WHERE i.reserved = 0"),
            [&root],
            |row| row.get::<_, i64>(0),
        )?;
    }
    if failed > 0 {
        uncertain += tx.query_row(
            &format!(
                "{scoped} SELECT coalesce(sum(i.reserved), 0) {from}
                 WHERE i.status = 'failed' AND json_extract(i.request_json, '$.rejected') IS NULL"
            ),
            [&root],
            |row| row.get::<_, i64>(0),
        )?;
    }
    let now = tx.now().0;
    let mut statement = tx.prepare_cached(&format!(
        "{scoped} SELECT a.started_at, coalesce(a.ended_at, ?2), a.waits
         FROM scoped CROSS JOIN tasks t ON t.run_id = scoped.id
         CROSS JOIN attempts a ON a.task_id = t.id ORDER BY a.started_at"
    ))?;
    let mut intervals = Vec::new();
    for row in statement.query_map(params![root, now], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get::<_, Option<String>>(2)?))
    })? {
        let (start, end, waits) = row?;
        let waits = waits.map_or(Ok(Vec::new()), |json| serde_json::from_str(&json))?;
        worked(start, end, &waits, &mut intervals);
    }
    intervals.sort_unstable();
    let (active_ms, worker_ms) = elapsed(&intervals);
    let created: i64 = tx.query_row(
        "SELECT created_at FROM runs WHERE id = ?1",
        [&root],
        |row| row.get(0),
    )?;
    Ok(Spent {
        tokens: tokens.unsigned_abs(),
        uncertain_tokens: uncertain.unsigned_abs(),
        calls: calls.unsigned_abs(),
        active_ms,
        worker_ms,
        wall_ms: now.saturating_sub(created).max(0),
    })
}

fn worked(mut start: i64, end: i64, waits: &[(i64, Option<i64>)], into: &mut Vec<(i64, i64)>) {
    for &(from, to) in waits {
        if from > start {
            into.push((start, from));
        }
        start = start.max(to.unwrap_or(end));
    }
    into.push((start, end.max(start)));
}

fn elapsed(intervals: &[(i64, i64)]) -> (i64, i64) {
    let mut active = 0;
    let mut worker = 0;
    let mut open: Option<(i64, i64)> = None;
    for &(start, end) in intervals {
        let end = end.max(start);
        worker += end - start;
        open = match open {
            Some((from, to)) if start <= to => Some((from, to.max(end))),
            Some((from, to)) => {
                active += to - from;
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((from, to)) = open {
        active += to - from;
    }
    (active, worker)
}

fn reached(tx: &Tx<'_>, run: RunId, reserve: u64) -> Result<Option<Limit>, StorageError> {
    let scope = scope(tx, run)?;
    let limits = allowed(tx, scope, run)?;
    let spent = spent(tx, scope)?;
    Ok(if limits.deadline_at.is_some_and(|at| tx.now().0 >= at) {
        Some(Limit::Deadline)
    } else if spent.active_ms >= limits.active_ms {
        Some(Limit::Time)
    } else if limits.calls.is_some_and(|calls| spent.calls >= calls) {
        Some(Limit::Calls)
    } else if spent.tokens.saturating_add(reserve) > limits.tokens {
        Some(Limit::Tokens)
    } else {
        None
    })
}

pub(super) fn check(tx: &Tx<'_>, run: RunId, reserve: u64) -> Result<Option<Limit>, StorageError> {
    let mut limit = reached(tx, run, reserve)?;
    while let Some(hit) = limit
        && let Scope::Objective(root) = scope(tx, run)?
        && super::objective::grow(tx, root, hit)?
    {
        limit = reached(tx, run, reserve)?;
    }
    Ok(limit)
}

pub(super) fn time_left(tx: &Tx<'_>, run: RunId) -> Result<i64, StorageError> {
    let scope = scope(tx, run)?;
    let limits = allowed(tx, scope, run)?;
    let spent = spent(tx, scope)?;
    let mut left = limits.active_ms - spent.active_ms;
    if let Some(at) = limits.deadline_at {
        left = left.min(at - tx.now().0);
    }
    Ok(left.max(0))
}

impl super::Database {
    pub fn time_left(&mut self, run: RunId) -> Result<std::time::Duration, StorageError> {
        let left = self.write(|tx| time_left(tx, run))?;
        Ok(std::time::Duration::from_millis(left.unsigned_abs()))
    }

    pub fn closing(&mut self, execution: &super::Execution) -> Result<bool, StorageError> {
        self.write(|tx| closing(tx, execution.run))
    }

    pub fn refused(
        &mut self,
        server: &str,
        reason: &str,
        asked: std::time::Duration,
    ) -> Result<(), StorageError> {
        let Ok(asked) = i64::try_from(asked.as_millis()) else {
            return Ok(());
        };
        self.write(|tx| {
            let now = tx.now().0;
            tx.execute("DELETE FROM refusals WHERE until <= ?1", [now])?;
            tx.execute(
                "INSERT INTO refusals VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (server) DO UPDATE SET reason = excluded.reason,
                     asked_ms = excluded.asked_ms, until = excluded.until",
                params![server, reason, asked, now.saturating_add(asked)],
            )?;
            Ok(())
        })
    }

    pub fn refusal(
        &mut self,
        server: &str,
    ) -> Result<Option<(String, std::time::Duration)>, StorageError> {
        self.write(|tx| {
            let now = tx.now().0;
            let found: Option<(String, i64, i64)> = tx
                .query_row(
                    "SELECT reason, asked_ms, until FROM refusals WHERE server = ?1 AND until > ?2",
                    params![server, now],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            Ok(found.map(|(reason, asked, until)| {
                let left = (until - now).min(asked).unsigned_abs();
                (reason, std::time::Duration::from_millis(left))
            }))
        })
    }

    pub fn wait_begins(&mut self, execution: &super::Execution) -> Result<(), StorageError> {
        self.write(|tx| {
            super::execution::owned(tx, execution)?;
            tx.execute(
                "UPDATE attempts SET waits = json_insert(coalesce(waits, '[]'), '$[#]',
                     json_array(?2, NULL)) WHERE id = ?1",
                params![execution.attempt.to_string(), tx.now().0],
            )?;
            Ok(())
        })
    }

    pub fn wait_ends(&mut self, execution: &super::Execution) -> Result<(), StorageError> {
        self.write(|tx| {
            super::execution::owned(tx, execution)?;
            tx.execute(
                "UPDATE attempts SET waits = json_set(waits, '$[#-1][1]', ?2) WHERE id = ?1",
                params![execution.attempt.to_string(), tx.now().0],
            )?;
            Ok(())
        })
    }

    pub fn out_of_time(&mut self, execution: &super::Execution) -> Result<(), StorageError> {
        let deadline = self.write(|tx| {
            Ok(limits(tx, scope(tx, execution.run)?)?
                .deadline_at
                .is_some_and(|at| tx.now().0 >= at))
        })?;
        self.exhaust(
            execution,
            if deadline {
                Limit::Deadline
            } else {
                Limit::Time
            },
            None,
        )
    }

    pub fn exhaust(
        &mut self,
        execution: &super::Execution,
        why: Limit,
        detail: Option<&str>,
    ) -> Result<(), StorageError> {
        self.write(|tx| {
            super::execution::owned(tx, execution)?;
            if why == Limit::Stalled {
                if super::objective::asynchronous(tx, execution.run)?
                    && !super::finish::unfinished_children(tx, execution.run)?.is_empty()
                {
                    let waiting = protocol::state::WaitReason::Dependency;
                    return super::delegate::park(tx, execution, waiting);
                }
                if !super::objective::coordinator(tx, execution.run)? {
                    return give_up(tx, execution.run, why, detail);
                }
            }
            halt(tx, execution, why, detail)
        })
    }
}

fn give_up(tx: &Tx<'_>, run: RunId, why: Limit, detail: Option<&str>) -> Result<(), StorageError> {
    let failed = protocol::state::RunState::Failed;
    let reason = detail.unwrap_or(why.reason());
    super::finish::finish(tx, run, failed, None, Some(reason))
}

pub(super) fn halt(
    tx: &Tx<'_>,
    execution: &super::Execution,
    why: Limit,
    detail: Option<&str>,
) -> Result<(), StorageError> {
    let spent_out = match why {
        Limit::Stalled => reached(tx, execution.run, 0)?,
        _ => None,
    };
    let (why, detail) = spent_out.map_or((why, detail), |limit| (limit, None));
    match scope(tx, execution.run)? {
        Scope::Objective(root) => {
            stop(tx, root, why.stop())?;
            tx.execute(
                "UPDATE objectives SET stop_detail = ?2 WHERE run_id = ?1 AND stop = ?3",
                params![root.to_string(), detail, why.stop()],
            )?;
            super::delegate::park(tx, execution, protocol::state::WaitReason::Input)
        }
        Scope::Tree(_) => give_up(tx, execution.run, why, detail),
    }
}

#[cfg(test)]
mod tests {
    use super::{elapsed, worked};

    #[test]
    fn overlapping_workers_count_once_for_active_time_and_each_for_worker_time() {
        assert_eq!(elapsed(&[]), (0, 0));
        assert_eq!(elapsed(&[(0, 10), (5, 15), (20, 25)]), (20, 25));
        assert_eq!(elapsed(&[(0, 30), (5, 10)]), (30, 35));
        assert_eq!(elapsed(&[(10, 5)]), (0, 0));
    }

    #[test]
    fn waiting_for_a_refusing_server_is_not_working_time() {
        let mut intervals = Vec::new();
        worked(
            0,
            100,
            &[(0, Some(10)), (20, Some(50)), (90, None)],
            &mut intervals,
        );
        worked(30, 40, &[], &mut intervals);
        intervals.sort_unstable();
        assert_eq!(elapsed(&intervals), (60, 60));
    }
}
