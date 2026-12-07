//! The running scheduler: concurrency, fairness, delegation, hibernation, pressure and restart.

use protocol::{
    ActivityView, AgentName, Decision, EventCursor, EventKind, ModelSettings, Permission, Purpose,
    Request, RequestId, Response, RunId, RunReport, TaskText, WorkspaceId, state::RunState,
};
use runtime::{
    agent::Runtime,
    id::{IdSource, SystemIds},
    paths::{DataDir, DataDirLock},
    resource::Sample,
    storage::{Database, Store},
};
use serde_json::json;
use std::{
    error::Error,
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tempfile::TempDir;
use tokio::time::{Instant, sleep, timeout};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const GIB: u64 = 1 << 30;
const DEADLINE: Duration = Duration::from_secs(30);

fn reply(content: &str) -> serde_json::Value {
    json!({ "response": { "content": content, "finish_reason": "stop" } })
}

fn calls(name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": "c1", "name": name, "arguments": arguments }] } })
}

struct Machine {
    cpus: usize,
    available: Arc<AtomicU64>,
}

impl Machine {
    fn with(cpus: usize, available: u64) -> Self {
        Self {
            cpus,
            available: Arc::new(AtomicU64::new(available)),
        }
    }

    fn probe(&self) -> impl Fn() -> Sample + Send + Sync + use<> {
        let (cpus, available) = (self.cpus, Arc::clone(&self.available));
        move || Sample {
            cpus,
            memory_total: Some(16 * GIB),
            memory_available: Some(available.load(Ordering::SeqCst)),
            ..Sample::default()
        }
    }
}

struct Fixture {
    temp: TempDir,
    lock: DataDirLock,
    machine: Machine,
}

impl Fixture {
    fn new(machine: Machine, script: serde_json::Value) -> TestResult<Self> {
        let temp = tempfile::tempdir()?;
        std::fs::create_dir(temp.path().join("work"))?;
        std::fs::write(temp.path().join("work/note.txt"), "heliotrope")?;
        std::fs::write(temp.path().join("script.json"), script.to_string())?;
        let lock = DataDir::resolve(Some(temp.path().join("data")), |_| None)?.lock()?;
        Ok(Self {
            temp,
            lock,
            machine,
        })
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    async fn start(&self) -> TestResult<Client> {
        let (database, _) = Database::open(&self.lock)?;
        let store = Store::spawn(database)?;
        let runtime =
            Runtime::start_sampled(store.clone(), self.data(), self.machine.probe()).await?;
        let mut client = Client {
            store,
            runtime,
            workspace: WorkspaceId::new(SystemIds.next_uuid()),
        };
        let setup = Request::Setup {
            root: self.temp.path().join("work"),
            model: ModelSettings::Mock {
                script: self.temp.path().join("script.json"),
            },
            make_default: true,
        };
        let Response::Workspace(view) = client.call(setup).await? else {
            return Err("no workspace".into());
        };
        client.workspace = view.id;
        Ok(client)
    }
}

struct Client {
    /// The same storage the runtime uses, to act as a second owner.
    store: Store,
    runtime: Runtime,
    workspace: WorkspaceId,
}

impl Client {
    async fn call(&self, request: Request) -> TestResult<Response> {
        let id = RequestId::new(SystemIds.next_uuid());
        self.runtime
            .handle(id, request)
            .await
            .map_err(|error| error.message.into())
    }

    async fn agent(&self, name: &str) -> TestResult {
        self.call(Request::CreateAgent {
            workspace: self.workspace,
            name: AgentName::try_from(name.to_owned())?,
            purpose: Purpose::try_from("helps".to_owned())?,
        })
        .await?;
        Ok(())
    }

    async fn submit(&self, agent: &str, task: &str) -> TestResult<RunId> {
        let response = self
            .call(Request::Submit {
                workspace: self.workspace,
                agent: AgentName::try_from(agent.to_owned())?,
                text: TaskText::try_from(task.to_owned())?,
            })
            .await?;
        match response {
            Response::Accepted(run) => Ok(run),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn allow_delegation(&self, agent: &str) -> TestResult {
        self.call(Request::SetPermission {
            workspace: self.workspace,
            agent: AgentName::try_from(agent.to_owned())?,
            tool: "delegate".to_owned(),
            permission: Permission::Allow,
        })
        .await?;
        Ok(())
    }

    async fn inspect(&self, run: RunId) -> TestResult<RunReport> {
        match self.call(Request::Inspect { run }).await? {
            Response::Report(report) => Ok(*report),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn activity(&self) -> TestResult<ActivityView> {
        let request = Request::Activity {
            workspace: self.workspace,
            after: EventCursor::START,
        };
        match self.call(request).await? {
            Response::Activity(view) => Ok(view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn until(&self, run: RunId, done: impl Fn(&RunReport) -> bool) -> TestResult<RunReport> {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let report = self.inspect(run).await?;
            if done(&report) {
                return Ok(report);
            }
            if Instant::now() > deadline {
                return Err(format!("never happened: {report:?}").into());
            }
            sleep(Duration::from_millis(5)).await;
        }
    }

    async fn finished(&self, run: RunId) -> TestResult<RunReport> {
        self.until(run, |r| {
            matches!(
                r.run.status,
                RunState::Completed | RunState::Failed | RunState::Cancelled
            )
        })
        .await
    }

    async fn all_rest(&self) -> TestResult {
        timeout(DEADLINE, async {
            while self.runtime.loaded_agents() > 0 {
                sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        Ok(())
    }
}

#[tokio::test]
async fn many_agents_share_one_place_fairly_and_then_rest() -> TestResult {
    let script = json!([{ "delay_ms": 3, "reply": reply("ok") }]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let agents = ["main", "a", "b", "c", "d", "e"];
    for name in &agents[1..] {
        client.agent(name).await?;
    }
    let mut runs = Vec::new();
    for name in agents {
        for n in 0..8 {
            runs.push((name, client.submit(name, &format!("task {n}")).await?));
        }
    }
    for (_, run) in &runs {
        let report = client.finished(*run).await?;
        assert_eq!(report.run.status, RunState::Completed);
        assert_eq!((report.attempts, report.steps.len()), (1, 1), "ran once");
    }
    // Idle agents hold no actor.
    client.all_rest().await?;

    client.runtime.shutdown().await;
    drop(client);
    let (database, _) = Database::open(&fixture.lock)?;
    let started: Vec<&str> = database
        .events_after(EventCursor::START, 10_000)?
        .iter()
        .filter_map(|event| match event.kind {
            EventKind::RunStarted { run } => runs.iter().find(|(_, r)| *r == run),
            _ => None,
        })
        .map(|(name, _)| *name)
        .collect();
    // Once every agent has work queued, none runs far ahead of the others.
    let early = &started[..24];
    for name in agents {
        let turns = early.iter().filter(|n| **n == name).count();
        assert!((2..=7).contains(&turns), "{name} {turns}: {started:?}");
    }
    Ok(())
}

#[tokio::test]
async fn delegation_works_with_a_single_place_and_asks_once() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "split",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "user", "contains": "the part", "reply": reply("42") },
        { "role": "tool", "contains": "42", "reply": reply("total is 42") }
    ]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let parent = client.submit("main", "split this").await?;
    client
        .until(parent, |r| r.run.status == RunState::Waiting)
        .await?;
    let question = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    assert_eq!(question.tool, "delegate");
    assert!(question.arguments.contains("the part"));
    let allow = Request::Decide {
        operation: question.operation,
        decision: Decision::AllowOnce,
    };
    client.call(allow.clone()).await?;
    assert!(client.call(allow).await.is_err(), "answered twice");

    let report = client.finished(parent).await?;
    assert_eq!(report.run.result.as_deref(), Some("total is 42"));
    assert_eq!(report.children.len(), 1);
    assert_eq!(report.children[0].status, RunState::Completed);
    client.all_rest().await
}

#[tokio::test]
async fn work_waits_under_memory_pressure_and_resumes_without_loss() -> TestResult {
    let script = json!([{ "reply": reply("ok") }]);
    let fixture = Fixture::new(Machine::with(4, 64 << 20), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "wait for room").await?;
    let report = client.until(run, |r| r.run.waiting.is_some()).await?;
    assert_eq!(
        report.run.waiting.as_deref(),
        Some("waiting for available memory")
    );
    assert_eq!((report.run.status, report.attempts), (RunState::Queued, 0));
    fixture.machine.available.store(8 * GIB, Ordering::SeqCst);
    assert_eq!(client.finished(run).await?.run.status, RunState::Completed);
    Ok(())
}

#[tokio::test]
async fn withdrawing_a_permission_stops_the_call_in_flight() -> TestResult {
    let script = json!([
        { "role": "user", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "delay_ms": 20_000, "reply": reply("the word is heliotrope") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "read the note").await?;
    // The file has been read and the model is now working with it.
    client.until(run, |r| r.steps.len() == 3).await?;
    let started = Instant::now();
    client
        .call(Request::SetPermission {
            workspace: client.workspace,
            agent: AgentName::main(),
            tool: "read_file".to_owned(),
            permission: Permission::Deny,
        })
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(report.run.result.is_none());
    client.all_rest().await?;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "waited for the model"
    );
    Ok(())
}

#[tokio::test]
async fn cancelling_and_restarting_mid_call_lose_nothing() -> TestResult {
    let script = json!([
        { "contains": "stop me", "delay_ms": 20_000, "reply": reply("never") },
        { "delay_ms": 150, "reply": reply("finished after restart") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let doomed = client.submit("sora", "stop me").await?;
    client.until(doomed, |r| r.steps.len() == 1).await?;
    client.call(Request::Cancel { run: doomed }).await?;
    assert_eq!(
        client.finished(doomed).await?.run.status,
        RunState::Cancelled
    );

    let kept = client.submit("main", "carry on").await?;
    client.until(kept, |r| r.steps.len() == 1).await?;
    client.runtime.shutdown().await;
    drop(client);

    let client = fixture.start().await?;
    let report = client.finished(kept).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished after restart"));
    assert_eq!(report.recoveries, 0, "a clean stop is not a crash");
    assert_eq!(
        client.inspect(doomed).await?.run.status,
        RunState::Cancelled
    );
    Ok(())
}

#[tokio::test]
async fn agents_delegating_in_a_ring_with_one_place_all_finish() -> TestResult {
    let ask = |agent: &str| calls("delegate", json!({ "agent": agent, "task": "leaf work" }));
    let script = json!([
        { "role": "user", "contains": "ring main", "delay_ms": 5, "reply": ask("a") },
        { "role": "user", "contains": "ring a", "delay_ms": 5, "reply": ask("b") },
        { "role": "user", "contains": "ring b", "delay_ms": 5, "reply": ask("main") },
        { "role": "user", "contains": "leaf", "reply": reply("leaf done") },
        { "role": "tool", "contains": "leaf done", "reply": reply("collected") }
    ]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let agents = ["main", "a", "b"];
    for name in &agents[1..] {
        client.agent(name).await?;
    }
    for name in agents {
        client.allow_delegation(name).await?;
    }
    let mut runs = Vec::new();
    for round in 0..4 {
        for name in agents {
            let task = format!("ring {name} {round}");
            runs.push(client.submit(name, &task).await?);
        }
    }
    for run in runs {
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("collected"));
        assert_eq!(report.children.len(), 1);
    }
    client.all_rest().await
}

#[tokio::test]
async fn a_failed_helper_is_reported_to_the_task_that_asked() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "split",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "doomed part" })) },
        { "role": "user", "contains": "doomed", "reply": { "terminal_error": "no such luck" } },
        { "role": "tool", "contains": "did not finish: no such luck",
          "reply": reply("sora could not do it") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.submit("main", "split this").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("sora could not do it"));
    assert_eq!(report.children[0].status, RunState::Failed);
    client.all_rest().await
}

#[tokio::test]
async fn concurrent_claims_have_exactly_one_winner() -> TestResult {
    let script = json!([{ "reply": reply("ok") }]);
    // Below the memory floor the runtime itself claims nothing.
    let fixture = Fixture::new(Machine::with(4, 64 << 20), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "contested").await?;
    let claims: Vec<_> = (0..64)
        .map(|_| {
            let store = client.store.clone();
            tokio::spawn(async move { store.call(move |db| db.claim(run)).await })
        })
        .collect();
    let mut won = 0;
    for claim in claims {
        won += u32::from(claim.await??.is_some());
    }
    assert_eq!(won, 1);
    Ok(())
}

#[tokio::test]
async fn an_expired_worker_is_refused_and_the_task_runs_again_once() -> TestResult {
    let script = json!([{ "delay_ms": 300, "reply": reply("accepted once") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "slow").await?;
    client.until(run, |r| r.steps.len() == 1).await?;
    // The claim runs out under the worker while the model is still answering.
    client.store.call(Database::recover).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("accepted once"));
    assert_eq!((report.attempts, report.recoveries), (2, 1));
    let answers = client.call(Request::Conversation {
        workspace: client.workspace,
        agent: AgentName::main(),
    });
    let Response::Conversation(messages) = answers.await? else {
        return Err("no conversation".into());
    };
    assert_eq!(messages.len(), 2, "{messages:?}");
    client.all_rest().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn work_arriving_as_an_agent_falls_asleep_is_never_lost() -> TestResult {
    let script = json!([{ "reply": reply("ok") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let mut previous = client.submit("main", "first").await?;
    for n in 0..300u64 {
        // Land at every point around the previous task finishing and the actor unloading.
        sleep(Duration::from_micros(n % 23 * 300)).await;
        let run = client.submit("main", &format!("task {n}")).await?;
        if n % 3 == 0 {
            client.finished(previous).await?;
        }
        previous = run;
        if n % 20 == 19 {
            client.finished(previous).await?;
        }
    }
    client.finished(previous).await?;
    client.all_rest().await
}

#[tokio::test]
async fn a_denied_action_never_happens_and_a_late_cancel_changes_nothing() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "split",
          "reply": calls("delegate", json!({ "agent": "sora", "task": "the part" })) },
        { "role": "tool", "contains": "the user denied", "reply": reply("did it myself") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let run = client.submit("main", "split this").await?;
    client
        .until(run, |r| r.run.status == RunState::Waiting)
        .await?;
    let question = client
        .activity()
        .await?
        .approvals
        .pop()
        .ok_or("not asked")?;
    client
        .call(Request::Decide {
            operation: question.operation,
            decision: Decision::Deny,
        })
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("did it myself"));
    assert!(report.children.is_empty());
    // Completion was committed first, so it stands.
    client.call(Request::Cancel { run }).await?;
    assert_eq!(client.inspect(run).await?.run.status, RunState::Completed);
    client.all_rest().await
}
