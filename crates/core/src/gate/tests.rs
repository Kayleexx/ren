use super::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use tokio::time::sleep;

async fn enter<'a>(gate: &'a ServerGate, since: &mut Option<Instant>) -> Result<Pass<'a>, String> {
    loop {
        let turn = gate.ready(PATIENCE, since).await?;
        if let Some(pass) = gate.pass(turn, true).await? {
            return Ok(pass);
        }
    }
}

const PATIENCE: Duration = Duration::from_secs(900);

fn gate(limit: usize) -> Arc<ServerGate> {
    Arc::new(ServerGate::new("m".to_owned(), Arc::new(Pool::new(limit))))
}

#[tokio::test(start_paused = true)]
async fn waiting_agents_try_a_refusing_server_one_at_a_time_and_all_finish_in_turn() {
    let gate = gate(4);
    let down = Arc::new(AtomicBool::new(true));
    let inside = Arc::new(AtomicUsize::new(0));
    let tried = Arc::new(Mutex::new(Vec::new()));
    gate.refuse("busy", Some(Duration::from_secs(10)));
    let agents: Vec<_> = (0..20)
        .map(|agent| {
            let (gate, down) = (Arc::clone(&gate), Arc::clone(&down));
            let (inside, tried) = (Arc::clone(&inside), Arc::clone(&tried));
            tokio::spawn(async move {
                let mut since = None;
                loop {
                    let Ok(_pass) = enter(&gate, &mut since).await else {
                        return false;
                    };
                    let together = inside.fetch_add(1, Ordering::SeqCst) + 1;
                    sleep(Duration::from_millis(50)).await;
                    inside.fetch_sub(1, Ordering::SeqCst);
                    if down.load(Ordering::SeqCst) {
                        assert_eq!(together, 1, "only one agent may try a refusing server");
                        crate::agent::lock(&tried).push((agent, Instant::now()));
                        gate.refuse("busy", Some(Duration::from_secs(10)));
                    } else {
                        gate.open();
                        return true;
                    }
                }
            })
        })
        .collect();
    sleep(Duration::from_secs(120)).await;
    down.store(false, Ordering::SeqCst);
    let recovered = Instant::now();
    for agent in agents {
        assert!(agent.await.is_ok_and(|finished| finished));
    }
    assert!(
        recovered.elapsed() < LONGEST * 2,
        "nobody waits its own round"
    );
    let tried = crate::agent::lock(&tried);
    let order: Vec<_> = tried.iter().map(|&(agent, _)| agent).collect();
    assert_eq!(order, (0..order.len()).collect::<Vec<_>>());
    assert!((3..=11).contains(&order.len()), "{order:?}");
    for pair in tried.windows(2) {
        assert!(pair[1].1 - pair[0].1 >= Duration::from_secs(10));
    }
}

#[tokio::test(start_paused = true)]
async fn waiting_ends_when_patience_runs_out_or_the_server_asks_for_more() {
    let gate = gate(1);
    let begun = Instant::now();
    gate.refuse("closed for an hour", Some(Duration::from_secs(3600)));
    let refused = enter(&gate, &mut None).await.map(|_| ());
    assert!(refused.is_err_and(|reason| {
        reason.starts_with("closed for an hour; it takes no more requests for")
    }));
    assert_eq!(
        begun.elapsed(),
        Duration::ZERO,
        "it does not wait for nothing"
    );

    gate.open();
    let mut since = None;
    let mut tries = 0;
    gate.refuse("busy", None);
    while let Ok(pass) = enter(&gate, &mut since).await {
        tries += 1;
        drop(pass);
        gate.refuse("busy", None);
    }
    assert!(begun.elapsed() <= PATIENCE);
    assert!((15..30).contains(&tries), "{tries}");
}

#[tokio::test(start_paused = true)]
async fn a_cancelled_try_passes_the_turn_on_and_an_answer_lets_everyone_in() {
    let gate = gate(2);
    gate.refuse("busy", None);
    let first = enter(&gate, &mut None).await;
    assert!(first.is_ok());
    let waiting = Arc::clone(&gate);
    let next = tokio::spawn(async move { enter(&waiting, &mut None).await.is_ok() });
    sleep(Duration::from_secs(5)).await;
    assert!(!next.is_finished());
    drop(first);
    assert!(next.await.is_ok_and(|entered| entered));

    let answering = enter(&gate, &mut None).await;
    gate.open();
    let beside = enter(&gate, &mut None).await;
    assert!(answering.is_ok() && beside.is_ok());
    assert!(gate.try_pass().is_none());
}

#[test]
fn accounts_have_their_own_places_and_models_their_own_refusals() {
    let gates = ServerGates::default();
    let key = |text: &str| Some(Secret::new(text.to_owned()));
    let busy = gates
        .of("https://a", key("one").as_ref(), "large", 1, false)
        .0;
    busy.refuse("busy", None);
    let same = gates
        .of("https://a", key("one").as_ref(), "large", 1, false)
        .0;
    assert!(same.current().is_some());
    let sibling = gates
        .of("https://a", key("one").as_ref(), "small", 1, false)
        .0;
    assert!(sibling.current().is_none());
    assert!(Arc::ptr_eq(&busy.pool, &sibling.pool));
    let other = gates
        .of("https://a", key("two").as_ref(), "large", 1, false)
        .0;
    assert!(other.current().is_none() && !Arc::ptr_eq(&busy.pool, &other.pool));
}

#[test]
fn servers_on_this_machine_share_places_but_never_each_others_refusals() {
    let gates = ServerGates::default();
    let key = Some(Secret::new("one".to_owned()));
    let dead = gates.of("http://localhost:1", None, "m", 1, true).0;
    dead.refuse("down", None);
    let healthy = gates.of("http://localhost:2", key.as_ref(), "m", 1, true).0;
    assert!(healthy.current().is_none());
    assert!(Arc::ptr_eq(&dead.pool, &healthy.pool));
}

#[test]
fn pauses_grow_are_bounded_and_never_undercut_the_server() {
    assert!(pause(1, None) < pause(3, None));
    assert!(pause(200, None) <= LONGEST * 5 / 4);
    for asked in [1, 90, 600].map(Duration::from_secs) {
        assert!(pause(1, Some(asked)) >= asked);
    }
}

#[tokio::test(start_paused = true)]
async fn absurd_waits_asked_by_a_server_are_survived() {
    for asked in [Duration::ZERO, Duration::from_secs(u64::MAX), Duration::MAX] {
        let gate = gate(1);
        gate.refuse("busy", Some(asked));
        assert!(gate.current().is_some());
    }
}

#[tokio::test(start_paused = true)]
async fn someone_waiting_in_person_never_queues_behind_background_work() {
    let gate = gate(1);
    let served = Arc::new(Mutex::new(Vec::new()));
    let holding = gate.try_pass();
    let mut waiting = Vec::new();
    for n in 0..200 {
        let (gate, served) = (Arc::clone(&gate), Arc::clone(&served));
        waiting.push(tokio::spawn(async move {
            let _pass = gate.pass(None, true).await;
            sleep(Duration::from_secs(1)).await;
            crate::agent::lock(&served).push(n);
        }));
    }
    sleep(Duration::from_millis(1)).await;
    let (mine, log) = (Arc::clone(&gate), Arc::clone(&served));
    let person = tokio::spawn(async move {
        let _pass = mine.pass(None, false).await;
        crate::agent::lock(&log).len()
    });
    sleep(Duration::from_millis(1)).await;
    drop(holding);
    assert!(person.await.is_ok_and(|ahead| ahead <= 1));
    for task in waiting {
        assert!(task.await.is_ok());
    }
    let served = crate::agent::lock(&served);
    assert_eq!(
        *served,
        (0..200).collect::<Vec<_>>(),
        "background work goes in turn"
    );
}
