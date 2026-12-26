use super::context::start;
use super::*;
use crate::storage::{Store, Written};
use std::time::{Duration, Instant};

type Outcome<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn part(execution: &Execution, invocation: InvocationId, at: usize, text: &str) -> Written {
    Written {
        run: execution.run,
        invocation,
        at,
        text: text.to_owned(),
    }
}

#[test]
fn saved_words_stay_in_order_and_only_for_an_open_call() -> Outcome {
    let (_temp, lock, mut db, workspace) = configured()?;
    let (_, execution) = start(&mut db, workspace, "tell me", 1)?;
    let first = begin(&mut db, &execution)?.ok_or("revoked")?;
    db.save_replies(&[part(&execution, first, 0, "a lost start ")])?;
    db.fail_invocation(&execution, first, None, true, "cut")?;
    let second = begin(&mut db, &execution)?.ok_or("revoked")?;
    db.save_replies(&[part(&execution, second, 0, "né ")])?;
    db.save_replies(&[part(&execution, first, 13, "too late")])?;
    db.save_replies(&[part(&execution, second, 9, "after a gap")])?;
    db.save_replies(&[part(&execution, second, 4, "saffron")])?;
    assert_eq!(
        db.unfinished_reply(execution.run)?.as_deref(),
        Some("né saffron")
    );

    db.cancel(execution.run)?;
    db.save_replies(&[part(&execution, second, 11, " tail")])?;
    let shown = db.conversation(workspace, &AgentName::main())?;
    let last = shown.last().ok_or("nothing")?;
    assert_eq!(
        (last.content.as_str(), last.incomplete),
        ("né saffron tail", true)
    );
    let (_, next) = start(&mut db, workspace, "go on", 2)?;
    let told = db.transcript(&next, usize::MAX)?;
    assert!(told.iter().all(|e| !e.message.content.contains("saffron")));
    db.cancel(next.run)?;

    db.delete_task(execution.run)?;
    let bytes = std::fs::read(lock.directory().database_path())?;
    assert!(!bytes.windows(7).any(|at| at == b"saffron"));
    Ok(())
}

#[tokio::test]
#[ignore = "release performance on a real disk"]
async fn saving_replies_does_not_slow_other_writes() -> Outcome {
    let (_temp, _lock, mut db, workspace) = configured()?;
    let mut open = Vec::new();
    for n in 0..8 {
        let name = AgentName::try_from(format!("a{n}"))?;
        db.create_agent(
            workspace,
            &name,
            &Purpose::try_from("writes".to_owned())?,
            request(100 + n),
        )?;
        let (run, _) = db.submit(workspace, &name, &task("write a lot")?, request(200 + n))?;
        let execution = db.claim(run)?.ok_or("not claimed")?;
        let invocation = begin(&mut db, &execution)?.ok_or("revoked")?;
        open.push((execution, invocation));
    }
    let store = Store::spawn(db)?;
    let mut found = Vec::new();
    for streaming in [false, true, false, true] {
        let text = "four words of text ".repeat(25);
        let (mut times, mut at) = (Vec::new(), 0);
        let mut saved = Instant::now();
        for n in 0..600_u32 {
            if streaming && saved.elapsed() > Duration::from_secs(1) {
                saved = Instant::now();
                let parts: Vec<Written> = open
                    .iter()
                    .map(|(execution, invocation)| part(execution, *invocation, at, &text))
                    .collect();
                at += text.len();
                let store = store.clone();
                tokio::spawn(async move { store.call(move |db| db.save_replies(&parts)).await });
            }
            let started = Instant::now();
            store
                .call(move |db| {
                    db.write(|tx| {
                        tx.execute("UPDATE sessions SET title = ?1", [n.to_string()])?;
                        Ok(())
                    })
                })
                .await?;
            times.push(started.elapsed());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        times.sort();
        println!(
            "streaming {streaming}: median {:?} p95 {:?} p99 {:?} worst {:?}",
            times[300], times[570], times[594], times[599]
        );
        found.push(times[300]);
    }
    assert!(found[1].min(found[3]) < found[0].max(found[2]) * 3 / 2);
    Ok(())
}
