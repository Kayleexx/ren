use super::*;
use protocol::{ConnectionQuery, MemoryDraft, MemoryEdit, MemoryKind, Urgency};
use std::time::{Duration, Instant};

fn draft(content: String) -> MemoryDraft {
    MemoryDraft {
        content,
        kind: MemoryKind::Fact,
        urgency: Urgency::Knowledge,
        owner: None,
        topics: Vec::new(),
    }
}

fn percentiles(samples: &mut [Duration]) -> [Duration; 3] {
    samples.sort_unstable();
    [50, 95, 99].map(|p| samples[(samples.len() - 1) * p / 100])
}

#[tokio::test]
#[ignore = "release benchmark for graph queries and the storage queue"]
async fn graph_scale_and_contention() -> TestResult {
    const EDGES: usize = 12_000;
    const HISTORY: usize = 500;
    const READERS: usize = 12;
    let (temp, lock, mut db, workspace) = configured()?;
    let main = AgentName::main();
    db.set_permission(workspace, &main, "shared_memory", Permission::Allow)?;
    let mut plain = Vec::new();
    let mut extract = Vec::new();
    for i in 0..EDGES {
        if i < 300 {
            let now = Instant::now();
            db.remember(
                workspace,
                &draft(format!("Plain benchmark record {i}")),
                request((i + 20_000) as u128),
            )?;
            plain.push(now.elapsed());
        }
        let subject = if i < EDGES / 3 {
            "hub".to_owned()
        } else {
            format!("node-{i}")
        };
        let now = Instant::now();
        db.remember(
            workspace,
            &draft(format!("graph: {subject} | depends_on | node-{}", i + 1)),
            request((i + 1) as u128),
        )?;
        extract.push(now.elapsed());
    }
    let mut head = db.remember(
        workspace,
        &draft("graph: history | primary_store | first | 0".to_owned()),
        request(30_001),
    )?;
    let mut updates = Vec::new();
    for i in 1..=HISTORY {
        let start = Instant::now();
        head = db.revise(
            workspace,
            head.id,
            head.revision,
            &MemoryEdit {
                content: Some(format!("graph: history | primary_store | revision-{i} | 0")),
                ..MemoryEdit::default()
            },
        )?;
        updates.push(start.elapsed());
    }
    let started = Instant::now();
    while db.project_connections()? {}
    println!(
        "edges={EDGES}; revisions={HISTORY}; projection={:?}",
        started.elapsed()
    );
    println!(
        "plain writes p50/p95/p99={:?}; graph writes={:?}; graph corrections={:?}",
        percentiles(&mut plain),
        percentiles(&mut extract),
        percentiles(&mut updates)
    );
    for (entity, recorded_through) in [
        ("node-8000", None),
        ("hub", None),
        ("history", Some((EDGES + 375) as i64)),
    ] {
        let query = ConnectionQuery {
            entity: Some(entity.to_owned()),
            recorded_through,
            ..Default::default()
        };
        let mut samples = Vec::new();
        for _ in 0..200 {
            let start = Instant::now();
            let found = db.connections(workspace, &main, &query)?;
            samples.push(start.elapsed());
            assert!(!found.claims.is_empty());
            assert_eq!(found.limited, entity == "hub");
        }
        println!("{entity} query p50/p95/p99={:?}", percentiles(&mut samples));
    }
    let mut samples = Vec::new();
    for _ in 0..50 {
        let start = Instant::now();
        let found = db.connections(workspace, &main, &ConnectionQuery::default())?;
        samples.push(start.elapsed());
        assert!(!found.claims.is_empty() && found.limited);
    }
    println!("overview query p50/p95/p99={:?}", percentiles(&mut samples));
    for text in ["n", "node-1", "hub"] {
        samples.clear();
        for _ in 0..50 {
            let start = Instant::now();
            let found = db.entities(workspace, &main, text)?;
            samples.push(start.elapsed());
            assert!(!found.matches.is_empty(), "{text}");
        }
        println!(
            "name search {text} p50/p95/p99={:?}",
            percentiles(&mut samples)
        );
    }
    for n in 0..READERS {
        let reader = format!("reader{n}");
        another(&mut db, workspace, &reader, 40_000 + n as u128)
            .map_err(|error| error.to_string())?;
        db.set_permission(
            workspace,
            &name(&reader)?,
            "shared_memory",
            Permission::Allow,
        )?;
    }
    let store = Store::spawn(db)?;
    let mut tasks = tokio::task::JoinSet::new();
    for n in 0..READERS {
        let store = store.clone();
        let reader = name(&format!("reader{n}"))?;
        tasks.spawn(async move {
            let mut samples = Vec::new();
            for _ in 0..40 {
                let queued = Instant::now();
                let reader = reader.clone();
                samples.push(
                    store
                        .call(move |db| {
                            let start = Instant::now();
                            let query = ConnectionQuery {
                                entity: Some("hub".to_owned()),
                                ..Default::default()
                            };
                            let result = db.connections(workspace, &reader, &query)?;
                            assert!(result.limited);
                            Ok((start.duration_since(queued), start.elapsed()))
                        })
                        .await?,
                );
            }
            Ok::<_, StorageError>(samples)
        });
    }
    let writer = store.clone();
    let changes = tokio::spawn(async move {
        for i in 0..80 {
            head = writer
                .call(move |db| {
                    db.revise(
                        workspace,
                        head.id,
                        head.revision,
                        &MemoryEdit {
                            content: Some(format!(
                                "graph: history | primary_store | concurrent-{i} | 0"
                            )),
                            ..MemoryEdit::default()
                        },
                    )
                })
                .await?;
        }
        Ok::<_, StorageError>(())
    });
    let mut queued = Vec::new();
    let mut served = Vec::new();
    while let Some(result) = tasks.join_next().await {
        for (waiting, running) in result?? {
            queued.push(waiting);
            served.push(running);
        }
    }
    changes.await??;
    assert_eq!(queued.len(), READERS * 40);
    println!(
        "{READERS} readers, 80 concurrent revisions; queue p50/p95/p99={:?}; service={:?}",
        percentiles(&mut queued),
        percentiles(&mut served)
    );
    let size: u64 = std::fs::read_dir(
        lock.directory()
            .database_path()
            .parent()
            .ok_or("no data directory")?,
    )?
    .filter_map(Result::ok)
    .filter_map(|item| item.metadata().ok())
    .map(|data| data.len())
    .sum();
    println!(
        "isolated workload directory={size} bytes; fixture root exists={}",
        temp.path().is_dir()
    );
    Ok(())
}
