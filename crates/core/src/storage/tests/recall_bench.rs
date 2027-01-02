use super::context::call_model;
use super::memory::{draft, private, recalled, started};
use super::*;
use crate::storage::recall::LEXICAL_SCORE;
use protocol::MemoryEdit;
use std::time::{Duration, Instant};

const NOTES: usize = 100_000;
const PATTERNS: [(&str, &str); 4] = [
    ("one match", "zzsingle"),
    ("sparse, 0.1%", "zzsparse"),
    ("broad, 10%", "zzbroad"),
    ("every note", "zzall"),
];

fn median(samples: &mut [Duration]) -> Duration {
    samples.sort_unstable();
    samples[samples.len() / 2]
}

fn percentiles(samples: &mut [Duration]) -> [Duration; 3] {
    samples.sort_unstable();
    [50, 95, 99].map(|p| samples[(samples.len() - 1) * p / 100])
}

#[tokio::test]
#[ignore = "release benchmark for recall selectivity, scope filtering and storage queue wait"]
async fn recall_selectivity_scopes_and_queue_wait() -> TestResult {
    let temp = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target"))?;
    let lock = DataDir::resolve(Some(temp.path().join("data")), |_| None)?.lock()?;
    let (mut db, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = db.setup(temp.path(), &model, false)?.id;
    let main = AgentName::main();
    for n in 0..NOTES {
        let mut text = format!("note {n} zzall filler{} about project {}", n % 500, n % 97);
        if n % 10 == 0 {
            text.push_str(" zzbroad");
        }
        if n % 1_000 == 0 {
            text.push_str(" zzsparse");
        }
        if n == 77 {
            text.push_str(" zzsingle");
        }
        let note = if n % 2 == 0 {
            private(&text, "main")?
        } else {
            draft(&text)
        };
        db.remember(workspace, &note, request(n as u128 + 1))?;
    }
    let plan: Vec<String> = db
        .connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN SELECT m.id FROM memory_text
             CROSS JOIN memory_revisions r ON r.seq = memory_text.rowid
             CROSS JOIN memories m ON m.id = r.memory_id AND m.revision = r.revision
             WHERE memory_text MATCH ?1 AND m.workspace_id = ?2 AND m.status = 'current'
             ORDER BY {LEXICAL_SCORE} DESC, m.updated_at DESC, m.id DESC LIMIT 6"
        ))?
        .query_map(
            rusqlite::params!["\"zzall\"*", workspace.to_string()],
            |row| row.get::<_, String>(3),
        )?
        .collect::<Result<_, _>>()?;
    println!("query plan: {plan:?}");

    let mut runs = Vec::new();
    for (shared, label) in [(false, "private notes only"), (true, "private and shared")] {
        db.set_permission(
            workspace,
            &main,
            "shared_memory",
            if shared {
                Permission::Allow
            } else {
                Permission::Deny
            },
        )?;
        println!("{label}");
        for (index, (name, word)) in PATTERNS.iter().enumerate() {
            let run = started(
                &mut db,
                workspace,
                "main",
                word,
                1_000_000 + index as u128 + if shared { 10 } else { 0 },
            )?;
            let candidates = Instant::now();
            let matched: i64 = db.connection.query_row(
                "SELECT count(*) FROM memory_text WHERE memory_text MATCH ?1",
                [format!("\"{word}\"*")],
                |row| row.get(0),
            )?;
            let selection = candidates.elapsed();
            let mut samples = Vec::new();
            for _ in 0..9 {
                let start = Instant::now();
                recalled(&mut db, &run)?;
                samples.push(start.elapsed());
            }
            println!(
                "  {name:<14} candidates {matched:>6} in {selection:>9?}; recall median {:?}",
                median(&mut samples)
            );
            if shared {
                runs.push(run);
            }
        }
    }

    let broad = runs.pop().ok_or("no run")?;
    let head = db.remember(
        workspace,
        &draft("a note that is corrected during the broad recalls"),
        request(9_000_000),
    )?;
    let store = Store::spawn(db)?;
    let reader = store.clone();
    let recalls = tokio::spawn(async move {
        let mut served = Vec::new();
        for _ in 0..20 {
            let run = broad.clone();
            served.push(
                reader
                    .call(move |db| {
                        let start = Instant::now();
                        recalled(db, &run).map_err(|e| StorageError::Corrupt(e.to_string()))?;
                        Ok(start.elapsed())
                    })
                    .await?,
            );
        }
        Ok::<_, StorageError>(served)
    });
    let writer = store.clone();
    let corrections = tokio::spawn(async move {
        let mut head = head;
        let mut waited = Vec::new();
        for i in 0..40 {
            let queued = Instant::now();
            let (next, wait) = writer
                .call(move |db| {
                    let wait = queued.elapsed();
                    let next = db.revise(
                        workspace,
                        head.id,
                        head.revision,
                        &MemoryEdit {
                            content: Some(format!("corrected {i} times")),
                            ..MemoryEdit::default()
                        },
                    )?;
                    Ok((next, wait))
                })
                .await?;
            head = next;
            waited.push(wait);
        }
        Ok::<_, StorageError>(waited)
    });
    let mut served = recalls.await??;
    let mut waited = corrections.await??;
    println!(
        "20 every-note recalls with 40 concurrent corrections: recall service p50/p95/p99 {:?}; correction queue wait p50/p95/p99 {:?}",
        percentiles(&mut served),
        percentiles(&mut waited)
    );
    Ok(())
}

type Samples = (Vec<Duration>, Vec<Duration>);

async fn timed<T: Send + 'static>(
    store: &Store,
    samples: &mut Samples,
    operation: impl FnOnce(&mut Database) -> Result<T, StorageError> + Send + 'static,
) -> Result<T, StorageError> {
    let queued = Instant::now();
    let (value, waited, served) = store
        .call(move |db| {
            let waited = queued.elapsed();
            let value = operation(db)?;
            Ok((value, waited, queued.elapsed() - waited))
        })
        .await?;
    samples.0.push(waited);
    samples.1.push(served);
    Ok(value)
}

async fn batches(store: Store, run: Execution) -> Result<[Samples; 2], StorageError> {
    let (mut admits, mut finishes) = (Samples::default(), Samples::default());
    let corrupt = |e: Box<dyn std::error::Error>| StorageError::Corrupt(e.to_string());
    for turn in 0..10 {
        let execution = run.clone();
        let (invocation, requests) = store
            .call(move |db| {
                let invocation = call_model(db, &execution).map_err(corrupt)?.0;
                db.heartbeat(&execution)?;
                let requests: Vec<ToolRequest> = (0..16)
                    .map(|n| ToolRequest {
                        call: ToolCall {
                            id: format!("t{turn}c{n}"),
                            name: "read_file".to_owned(),
                            arguments: serde_json::json!({ "path": format!("f{turn}-{n}") }),
                            origin: None,
                            extra: None,
                        },
                        tool: Some("read_file"),
                        effect: Effect::ReadOnly,
                        refusal: None,
                        edit: None,
                    })
                    .collect();
                let calls = requests.iter().map(|r| r.call.clone()).collect();
                db.record_tool_turn(&execution, invocation, &answer("", calls))?;
                Ok((invocation, requests))
            })
            .await?;
        let execution = run.clone();
        let ids: Vec<String> = requests.iter().map(|r| r.call.id.clone()).collect();
        let gates = timed(&store, &mut admits, move |db| {
            db.admit(&execution, invocation, requests, 4)
        })
        .await?;
        for (gate, id) in gates.into_iter().zip(ids) {
            if let Gate::Run(operation) = gate {
                let execution = run.clone();
                timed(&store, &mut finishes, move |db| {
                    db.finish_tool(&execution, operation, &id, true, &"x".repeat(2000))
                })
                .await?;
            }
        }
    }
    Ok([admits, finishes])
}

#[tokio::test]
#[ignore = "release benchmark for tool commits queueing behind recall and projection"]
async fn tool_commits_under_mixed_load() -> TestResult {
    let temp = tempfile::tempdir_in(concat!(env!("CARGO_MANIFEST_DIR"), "/../../target"))?.keep();
    println!("the database stays in {} if this fails", temp.display());
    let lock = DataDir::resolve(Some(temp.join("data")), |_| None)?.lock()?;
    let (mut db, _) = Database::open(&lock)?;
    let model = ModelSettings::Mock {
        script: "/s".into(),
    };
    let workspace = db.setup(&temp, &model, false)?.id;
    for n in 0..NOTES {
        let text = format!("note {n} zzall about project {}", n % 97);
        db.remember(workspace, &draft(&text), request(n as u128 + 1))?;
    }
    for n in 0..4 {
        let name = format!("w{n}");
        let purpose = Purpose::try_from("helps".to_owned())?;
        db.create_agent(
            workspace,
            &AgentName::try_from(name)?,
            &purpose,
            request(5_000_000 + n),
        )?;
    }
    db.set_permission(
        workspace,
        &AgentName::main(),
        "shared_memory",
        Permission::Allow,
    )?;
    let graphed: Vec<_> = (0..4_000)
        .map(|n| format!("graph: service{n} | uses | store{}", n % 40))
        .collect();
    for (n, line) in graphed.iter().enumerate() {
        db.remember(
            workspace,
            &private(line, "main")?,
            request(8_000_000 + n as u128),
        )?;
    }
    let store = Store::spawn(db)?;
    for (round, label) in ["alone", "with broad recalls", "with graph projection"]
        .into_iter()
        .enumerate()
    {
        let (broad, writers) = store
            .call(move |db| {
                let corrupt = |e: Box<dyn std::error::Error>| StorageError::Corrupt(e.to_string());
                let id = 6_000_000 + round as u128 * 10;
                let broad = started(db, workspace, "main", "zzall", id).map_err(corrupt)?;
                db.cancel(broad.run)?;
                let writers = (0..4)
                    .map(|n| started(db, workspace, &format!("w{n}"), "read", id + 1 + n))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(corrupt)?;
                let unbounded = protocol::Budget {
                    tokens: u64::MAX / 4,
                    calls: None,
                    active_secs: 86_400,
                    deadline: None,
                    helpers: 1,
                    review: false,
                    grows: false,
                };
                let (run, _) = db.submit_with(
                    workspace,
                    &AgentName::main(),
                    &TaskText::try_from("zzall".to_owned())
                        .map_err(|e| StorageError::Corrupt(e.to_owned()))?,
                    request(id + 5),
                    Some(&unbounded),
                    None,
                )?;
                let broad = db.claim(run)?.ok_or(StorageError::Superseded)?;
                Ok((broad, writers))
            })
            .await?;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let background = {
            let (store, stop) = (store.clone(), stop.clone());
            tokio::spawn(async move {
                let mut passes = 0;
                while round > 0 && !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    let run = broad.clone();
                    store
                        .call(move |db| match round {
                            1 => recalled(db, &run)
                                .map(drop)
                                .map_err(|e| StorageError::Corrupt(e.to_string())),
                            _ => db.project_connections().map(drop),
                        })
                        .await?;
                    passes += 1;
                }
                Ok::<_, StorageError>(passes)
            })
        };
        let started = Instant::now();
        let running: Vec<_> = writers
            .iter()
            .map(|run| tokio::spawn(batches(store.clone(), run.clone())))
            .collect();
        let mut all: [Samples; 2] = Default::default();
        for writer in running {
            for (total, part) in all.iter_mut().zip(writer.await??) {
                total.0.extend(part.0);
                total.1.extend(part.1);
            }
        }
        let elapsed = started.elapsed();
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let finished = writers.clone();
        store
            .call(move |db| {
                finished
                    .iter()
                    .try_for_each(|run| db.cancel(run.run).map(drop))
            })
            .await?;
        store
            .call(|db| {
                let found: String =
                    db.connection
                        .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
                match found.as_str() {
                    "ok" => Ok(()),
                    _ => Err(StorageError::Corrupt(found)),
                }
            })
            .await?;
        println!(
            "{label}: 640 results in {elapsed:?}, {} background passes",
            background.await??
        );
        for (name, (mut waited, mut served)) in ["admit 16", "one result"].into_iter().zip(all) {
            println!(
                "  {name:<11} wait p50/p95/p99 {:?}; commit p50/p95/p99 {:?}",
                percentiles(&mut waited),
                percentiles(&mut served)
            );
        }
    }
    std::fs::remove_dir_all(temp)?;
    Ok(())
}
