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
