use super::{
    Database, StorageError, Tx, history,
    learn::{self, Dream, LearnJob},
    parse_id,
};
use protocol::{LearningMode, ModelSettings, WorkspaceId};
use rusqlite::params;

const ENOUGH: usize = 5;
const BATCH: usize = 10;
const EPISODE_CHARS: usize = 600;
pub(super) const MAX_WAITING_SUGGESTIONS: u32 = 10;
pub(super) const WAITING: &str = "(SELECT count(*) FROM memories m WHERE m.agent_id = a.id
    AND m.status = 'proposed' AND EXISTS (SELECT 1 FROM evidence e WHERE e.memory_id = m.id
        AND e.source = 'suggested while dreaming'))";

struct Episode {
    seq: i64,
    run: String,
    text: String,
    goal: bool,
}

struct Waiting {
    agent: String,
    workspace: String,
    done: i64,
    deep: Option<i64>,
    requested: bool,
}

fn episodes(
    tx: &Tx<'_>,
    agent: &str,
    after: i64,
    newest: bool,
) -> Result<Vec<Episode>, StorageError> {
    let order = if newest { "DESC" } else { "ASC" };
    let mut found = tx
        .prepare_cached(&format!(
            "SELECT v.seq, e.run_id, v.content,
                 EXISTS (SELECT 1 FROM objectives o WHERE o.run_id = e.run_id)
             FROM memories m JOIN memory_revisions v ON v.memory_id = m.id AND v.revision = 1
             JOIN evidence e ON e.memory_id = m.id AND e.revision = 1
             JOIN runs r ON r.id = e.run_id AND r.withheld = 0
             WHERE m.agent_id = ?1 AND m.kind = 'experience' AND m.status = 'current'
                 AND v.seq > ?2
             ORDER BY v.seq {order} LIMIT ?3"
        ))?
        .query_map(params![agent, after, BATCH as i64], |row| {
            Ok(Episode {
                seq: row.get(0)?,
                run: row.get(1)?,
                text: row.get(2)?,
                goal: row.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if newest {
        found.reverse();
    }
    Ok(found)
}

fn answered(tx: &Tx<'_>, agent: &str) -> Result<(), StorageError> {
    tx.execute(
        "UPDATE dreams SET deep_seq = NULL, requested = 0 WHERE agent_id = ?1",
        [agent],
    )?;
    Ok(())
}

fn told_elsewhere(tx: &Tx<'_>, run: &str, model: &ModelSettings) -> Result<bool, StorageError> {
    let told: Option<String> = tx.query_row(
        "SELECT json_extract(config_json, '$.model') FROM runs WHERE id = ?1",
        [run],
        |row| row.get(0),
    )?;
    let told: Option<ModelSettings> = told.map(|json| serde_json::from_str(&json)).transpose()?;
    Ok(told.is_some_and(|told| told.place() != model.place()))
}

fn job(tx: &Tx<'_>, waiting: Waiting, day: i64) -> Result<Option<LearnJob>, StorageError> {
    let Waiting {
        agent,
        workspace,
        done,
        deep,
        requested,
    } = waiting;
    let Some(model) = learn::model_of(tx, &workspace, &agent)? else {
        return Ok(None);
    };
    let mode = learn::mode(tx, &workspace)?;
    if !learn::allowed(mode, Some(&model)) {
        if requested {
            answered(tx, &agent)?;
        }
        return Ok(None);
    }
    if mode == LearningMode::Manual && !requested {
        return Ok(None);
    }
    let suggestions: u32 = tx.query_row(
        &format!("SELECT {WAITING} FROM agents a WHERE a.id = ?1"),
        [&agent],
        |row| row.get(0),
    )?;
    if suggestions >= MAX_WAITING_SUGGESTIONS {
        if requested && deep.is_none() {
            answered(tx, &agent)?;
        }
        return Ok(None);
    }
    let found = match deep {
        Some(after) => episodes(tx, &agent, after, false)?,
        None => episodes(tx, &agent, done, true)?,
    };
    let Some(upto) = found.last().map(|episode| episode.seq) else {
        if deep.is_some() || requested {
            answered(tx, &agent)?;
        }
        return Ok(None);
    };
    let due = deep.is_some()
        || requested
        || found.len() >= ENOUGH
        || found.iter().any(|episode| episode.goal);
    if !due {
        return Ok(None);
    }
    let refusing = history::any_denied(tx)?;
    let mut transcript = String::new();
    let mut runs = Vec::new();
    for episode in found {
        if told_elsewhere(tx, &episode.run, &model)?
            || (refusing && history::barred(tx, &agent, parse_id(episode.run.clone())?)?)
        {
            continue;
        }
        let text: String = episode.text.chars().take(EPISODE_CHARS).collect();
        transcript.push_str(&text);
        transcript.push_str("\n\n");
        runs.push((episode.run, text));
    }
    let dream = Dream {
        upto,
        deep: deep.is_some(),
    };
    let mut job = learn::dream_job(tx, workspace, agent, model, transcript, runs, dream)?;
    if !learn::reserve(tx, &mut job, day)? {
        return Ok(None);
    }
    Ok(Some(job))
}

impl Database {
    pub fn next_dream_job(&mut self) -> Result<Option<LearnJob>, StorageError> {
        let day = learn::today(self.clock.now());
        self.write(|tx| {
            let waiting = tx
                .prepare_cached(
                    "SELECT a.id, a.workspace_id, coalesce(d.done_seq, 0), d.deep_seq,
                         coalesce(d.requested, 0)
                     FROM agents a LEFT JOIN dreams d ON d.agent_id = a.id
                     ORDER BY coalesce(d.requested, 0) DESC, coalesce(d.at, 0), a.rowid",
                )?
                .query_map([], |row| {
                    Ok(Waiting {
                        agent: row.get(0)?,
                        workspace: row.get(1)?,
                        done: row.get(2)?,
                        deep: row.get(3)?,
                        requested: row.get(4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for waiting in waiting {
                if let Some(found) = job(tx, waiting, day)? {
                    return Ok(Some(found));
                }
            }
            Ok(None)
        })
    }

    pub fn dream(
        &mut self,
        workspace: WorkspaceId,
        deep: bool,
        stop: bool,
    ) -> Result<(), StorageError> {
        let workspace = workspace.to_string();
        self.write(|tx| {
            if stop {
                tx.execute(
                    "UPDATE dreams SET deep_seq = NULL, requested = 0 WHERE agent_id IN
                     (SELECT id FROM agents WHERE workspace_id = ?1)",
                    [&workspace],
                )?;
                return Ok(());
            }
            let deep = deep.then_some(0_i64);
            tx.execute(
                "INSERT INTO dreams (agent_id, requested, deep_seq)
                 SELECT id, 1, ?2 FROM agents WHERE workspace_id = ?1
                 ON CONFLICT (agent_id) DO UPDATE SET requested = 1, attempts = 0,
                     deep_seq = coalesce(excluded.deep_seq, deep_seq)",
                params![workspace, deep],
            )?;
            tx.execute(
                "UPDATE learn_jobs SET requested = 1, attempts = 0 WHERE session_id IN
                 (SELECT s.id FROM sessions s JOIN agents a ON a.id = s.agent_id
                  WHERE a.workspace_id = ?1) AND upto_seq > done_seq",
                [&workspace],
            )?;
            Ok(())
        })
    }
}
