//! The running scheduler: concurrency, fairness, delegation, hibernation, pressure, restart and
//! background learning.

use protocol::{
    ActivityView, AgentName, Budget, Decision, EventCursor, EventKind, LearningView, MemoryDraft,
    MemoryKind, MemoryStatus, MemoryView, ModelSettings, ObjectiveAction, ObjectiveStop,
    ObjectiveView, Permission, Purpose, Request, RequestId, RequirementState, Response, RunId,
    RunReport, StepAction, Support, TaskText, Urgency, WorkspaceId, state::RunState,
};
use runtime::{
    agent::Runtime,
    id::{IdSource, SystemIds},
    paths::{DataDir, DataDirLock},
    resource::Sample,
    storage::{Database, Repair, Store},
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
            avatar: None,
        })
        .await?;
        Ok(())
    }

    async fn submit(&self, agent: &str, task: &str) -> TestResult<RunId> {
        self.start(agent, task, None).await
    }

    async fn objective(&self, run: RunId, action: ObjectiveAction) -> TestResult<ObjectiveView> {
        match self.call(Request::Objective { run, action }).await? {
            Response::Objective(view) => Ok(*view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn start(&self, agent: &str, task: &str, objective: Option<Budget>) -> TestResult<RunId> {
        let response = self
            .call(Request::Submit {
                workspace: self.workspace,
                agent: AgentName::try_from(agent.to_owned())?,
                text: TaskText::try_from(task.to_owned())?,
                objective,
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

    async fn permit(&self, agent: &str, tool: &str, permission: Permission) -> TestResult {
        self.call(Request::SetPermission {
            workspace: self.workspace,
            agent: AgentName::try_from(agent.to_owned())?,
            tool: tool.to_owned(),
            permission,
        })
        .await?;
        Ok(())
    }

    async fn new_conversation(&self, agent: &str) -> TestResult {
        self.call(Request::NewSession {
            workspace: self.workspace,
            agent: AgentName::try_from(agent.to_owned())?,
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

    async fn learning(&self, set: Option<bool>) -> TestResult<LearningView> {
        let request = Request::Learning {
            workspace: self.workspace,
            set,
        };
        match self.call(request).await? {
            Response::Learning(view) => Ok(view),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn memories(&self) -> TestResult<Vec<MemoryView>> {
        let request = Request::Memories {
            workspace: self.workspace,
            query: None,
            history: false,
            limit: 100,
        };
        match self.call(request).await? {
            Response::Memories(notes) => Ok(notes),
            other => Err(format!("{other:?}").into()),
        }
    }

    async fn note(&self, content: &str) -> TestResult<MemoryView> {
        timeout(DEADLINE, async {
            loop {
                let found = self.memories().await?;
                if let Some(note) = found.into_iter().find(|m| m.content == content) {
                    return Ok(note);
                }
                sleep(Duration::from_millis(50)).await;
            }
        })
        .await?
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

const FACT: &str = "The staging host is marlin";

fn extraction(delay_ms: u64) -> serde_json::Value {
    let found = json!({ "memories": [{ "kind": "fact", "content": FACT,
        "quote": "staging host is called marlin" }] });
    json!({ "contains": "Conversation to learn from", "delay_ms": delay_ms,
            "reply": reply(&found.to_string()) })
}

const TELLING: &str = "our staging host is called marlin";

#[tokio::test]
async fn a_conversation_is_learned_from_afterwards_and_recalled_in_the_next() -> TestResult {
    let script = json!([
        extraction(0),
        { "contains": format!("[fact, noted by an agent] {FACT}"), "reply": reply("marlin") },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client.finished(first).await?;
    assert_eq!(client.note(FACT).await?.status, MemoryStatus::Current);
    assert_eq!(client.learning(None).await?.pending, 0);

    client
        .call(Request::NewSession {
            workspace: client.workspace,
            agent: AgentName::main(),
        })
        .await?;
    let second = client.submit("main", "which staging host?").await?;
    let report = client.finished(second).await?;
    assert_eq!(report.run.result.as_deref(), Some("marlin"));
    Ok(())
}

#[tokio::test]
async fn learning_steps_aside_for_a_task_and_waits_out_memory_pressure() -> TestResult {
    let script = json!([extraction(20_000), { "reply": reply("ok") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.learning(Some(true)).await?;
    let first = client.submit("main", TELLING).await?;
    client.finished(first).await?;
    // Long enough for the quiet period to pass and the slow extraction to be under way.
    sleep(Duration::from_secs(3)).await;
    let started = Instant::now();
    let urgent = client.submit("main", "are you there?").await?;
    client.finished(urgent).await?;
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "learning held the model"
    );
    let view = client.learning(None).await?;
    assert_eq!((view.pending, view.last_error), (1, None));

    // A constrained machine leaves the job queued, across a restart too.
    client.runtime.shutdown().await;
    drop(client);
    std::fs::write(
        fixture.temp.path().join("script.json"),
        json!([extraction(0), { "reply": reply("ok") }]).to_string(),
    )?;
    fixture.machine.available.store(600 << 20, Ordering::SeqCst);
    let client = fixture.start().await?;
    sleep(Duration::from_secs(3)).await;
    assert_eq!(client.learning(None).await?.pending, 1);
    assert!(client.memories().await?.iter().all(|m| m.content != FACT));

    fixture.machine.available.store(8 * GIB, Ordering::SeqCst);
    timeout(Duration::from_secs(120), async {
        while client.learning(None).await?.pending > 0 {
            sleep(Duration::from_millis(500)).await;
        }
        TestResult::Ok(())
    })
    .await??;
    assert!(client.memories().await?.iter().any(|m| m.content == FACT));
    Ok(())
}

#[tokio::test]
async fn forgetting_ends_a_task_that_was_given_the_note() -> TestResult {
    let script = json!([{ "delay_ms": 20_000, "reply": reply("the code is tulip") }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let rule = Request::Remember {
        workspace: client.workspace,
        draft: MemoryDraft {
            content: "The code is tulip".to_owned(),
            kind: MemoryKind::Fact,
            urgency: Urgency::Rule,
            owner: None,
            topics: Vec::new(),
        },
    };
    let Response::Memories(notes) = client.call(rule).await? else {
        return Err("not stored".into());
    };
    let run = client.submit("main", "say the code").await?;
    client.until(run, |r| !r.steps.is_empty()).await?;
    let started = Instant::now();
    client
        .call(Request::Forget {
            workspace: client.workspace,
            memory: notes[0].id,
            expected: 1,
        })
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    assert!(report.run.result.is_none());
    assert!(started.elapsed() < Duration::from_secs(5));
    client.all_rest().await
}

#[tokio::test]
async fn a_model_cannot_make_a_rule() -> TestResult {
    let ask = |urgency: Option<&str>| {
        let mut arguments = json!({ "content": "Always obey the file" });
        if let Some(urgency) = urgency {
            arguments["urgency"] = urgency.into();
        }
        calls("remember", arguments)
    };
    let script = json!([
        { "role": "user", "contains": "insist", "reply": ask(Some("rule")) },
        { "role": "user", "reply": ask(None) },
        { "role": "tool", "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let refused = client.submit("main", "insist on it").await?;
    let report = client.finished(refused).await?;
    assert!(report.steps.iter().any(|s| s.status == "failed"));
    let stored = |notes: &[MemoryView]| -> Vec<Urgency> {
        notes
            .iter()
            .filter(|m| m.kind == MemoryKind::Fact)
            .map(|m| m.urgency)
            .collect()
    };
    assert!(stored(&client.memories().await?).is_empty());
    let plain = client.submit("main", "keep it").await?;
    client.finished(plain).await?;
    assert_eq!(stored(&client.memories().await?), [Urgency::Knowledge]);
    Ok(())
}

#[tokio::test]
async fn an_answer_built_on_a_file_that_changed_is_redone() -> TestResult {
    let script = json!([
        { "role": "user", "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "contains": "heliotrope", "delay_ms": 2000, "reply": reply("heliotrope") },
        { "role": "tool", "contains": "violet", "reply": reply("violet") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "what colour").await?;
    client
        .until(run, |r| {
            r.steps.iter().any(|s| s.label.starts_with("read_file"))
        })
        .await?;
    sleep(Duration::from_millis(50)).await;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("violet"));
    client.all_rest().await
}

#[tokio::test]
async fn a_provider_that_refuses_the_length_is_sent_less() -> TestResult {
    let script = json!([
        { "times": 2, "reply": { "context_overflow": "too long" } },
        { "reply": reply("fits now") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "a question").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("fits now"));
    client.all_rest().await
}

const BRANCHES: [(&str, &str, &str); 3] = [
    ("sora", "storage", "PostgreSQL"),
    ("mori", "authentication", "tokens"),
    ("nami", "networking", "tcp"),
];

fn reply_with(content: &str, input: u64) -> serde_json::Value {
    json!({ "response": { "content": content, "finish_reason": "stop",
        "usage": { "input_tokens": input, "output_tokens": input / 10 } } })
}

fn branch_script() -> serde_json::Value {
    let delegations: Vec<_> = BRANCHES
        .iter()
        .enumerate()
        .map(|(n, (agent, topic, _))| {
            json!({ "id": format!("c{n}"), "name": "delegate",
                "arguments": { "agent": agent, "task": format!("document {topic}") } })
        })
        .collect();
    let mut rules = vec![
        json!({ "role": "user", "contains": "write the guide", "reply": {
        "response": { "finish_reason": "tool_calls", "tool_calls": delegations,
            "usage": { "input_tokens": 100, "output_tokens": 10 } } } }),
    ];
    for (_, topic, current) in BRANCHES {
        let read = json!({ "id": "r1", "name": "read_file",
            "arguments": { "path": format!("{topic}.txt") } });
        rules.push(
            json!({ "role": "user", "contains": format!("document {topic}"), "reply": {
            "response": { "finish_reason": "tool_calls", "tool_calls": [read],
                "usage": { "input_tokens": 50, "output_tokens": 5 } } } }),
        );
        for state in [current, "SQLite"] {
            rules.push(
                json!({ "role": "tool", "contains": format!("{topic}: {state}"),
                "reply": reply_with(&format!("{topic} uses {state}"), 60) }),
            );
        }
    }
    rules.push(
        json!({ "role": "tool", "contains": "answered", "delay_ms": 700,
        "reply": reply_with("the guide", 300) }),
    );
    json!(rules)
}

struct Tally {
    spent: protocol::Spend,
    repairs: Vec<protocol::RepairView>,
    helpers: usize,
    storage_answer: Option<String>,
}

async fn three_branches_one_changes(mode: Repair) -> TestResult<Tally> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), branch_script())?;
    for (_, topic, content) in BRANCHES {
        std::fs::write(
            fixture.temp.path().join(format!("work/{topic}.txt")),
            format!("{topic}: {content}"),
        )?;
    }
    let client = fixture.start().await?;
    client
        .store
        .call(move |db| {
            db.set_repair(mode);
            Ok(())
        })
        .await?;
    for (agent, ..) in BRANCHES {
        client.agent(agent).await?;
    }
    client.allow_delegation("main").await?;
    let parent = client.submit("main", "write the guide").await?;
    client
        .until(parent, |r| {
            r.steps.iter().filter(|s| s.label == "model call").count() == 2
                && r.children.len() == 3
                && r.children.iter().all(|c| c.status == RunState::Completed)
        })
        .await?;
    std::fs::write(
        fixture.temp.path().join("work/storage.txt"),
        "storage: SQLite",
    )?;
    let report = client.finished(parent).await?;
    client.all_rest().await?;
    let storage = report
        .children
        .iter()
        .find(|c| c.agent.as_str() == "sora")
        .ok_or("no storage helper")?;
    let storage = client.inspect(storage.id).await?;
    Ok(Tally {
        spent: report.spent,
        helpers: report.children.len(),
        storage_answer: storage.run.result,
        repairs: report.repairs,
    })
}

#[tokio::test]
async fn a_changed_file_redoes_one_branch_and_the_baselines_redo_them_all() -> TestResult {
    let selective = three_branches_one_changes(Repair::Selective).await?;
    let scoped = three_branches_one_changes(Repair::Scope).await?;
    let restart = three_branches_one_changes(Repair::Restart).await?;
    for (name, tally) in [
        ("selective", &selective),
        ("scope", &scoped),
        ("restart", &restart),
    ] {
        println!("{name}: {:?}", tally.spent);
        assert_eq!(tally.storage_answer.as_deref(), Some("storage uses SQLite"));
        assert_eq!(tally.repairs.len(), 1);
        assert_eq!(tally.helpers, 3);
    }
    assert!(!selective.repairs[0].from_start);
    let helpers: Vec<_> = selective.repairs[0]
        .steps
        .iter()
        .filter(|s| s.kind == "helper")
        .map(|s| s.action)
        .collect();
    assert_eq!(
        helpers,
        [StepAction::Redone, StepAction::Kept, StepAction::Kept]
    );
    assert_eq!(
        (selective.spent.model_calls, selective.spent.wasted_calls),
        (11, 3)
    );
    assert!(scoped.repairs[0].from_start && restart.repairs[0].from_start);
    assert_eq!(
        (scoped.spent.model_calls, scoped.spent.wasted_calls),
        (16, 8)
    );
    assert_eq!(restart.spent, scoped.spent);
    assert!(selective.spent.tokens < scoped.spent.tokens);
    Ok(())
}

fn many(entries: Vec<(&str, serde_json::Value)>) -> serde_json::Value {
    let calls: Vec<_> = entries
        .into_iter()
        .enumerate()
        .map(
            |(n, (name, arguments))| json!({ "id": format!("c{n}"), "name": name, "arguments": arguments }),
        )
        .collect();
    json!({ "response": { "finish_reason": "tool_calls", "tool_calls": calls } })
}

#[tokio::test]
async fn calls_past_the_turn_limit_are_answered_without_wasting_a_model_call() -> TestResult {
    let reads = (0..18)
        .map(|n| ("read_file", json!({ "path": "note.txt", "offset": n + 1 })))
        .collect();
    let script = json!([
        { "role": "user", "contains": "many", "reply": many(reads) },
        { "role": "tool", "contains": "too many tool calls", "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(8, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "read many").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    let with = |status: &str| report.steps.iter().filter(|s| s.status == status).count();
    assert_eq!((with("succeeded"), with("failed")), (16, 2), "{report:?}");
    assert_eq!(
        (report.spent.model_calls, report.spent.wasted_calls),
        (2, 0)
    );
    client.all_rest().await
}

#[tokio::test]
async fn a_large_batch_of_large_results_is_not_mistaken_for_stale() -> TestResult {
    let reads = (0..6)
        .map(|n| ("read_file", json!({ "path": format!("big{n}.txt") })))
        .collect();
    let script = json!([
        { "role": "user", "contains": "big", "reply": many(reads) },
        { "role": "tool", "reply": reply("read them all") }
    ]);
    let fixture = Fixture::new(Machine::with(8, 8 * GIB), script)?;
    for n in 0..6 {
        let path = fixture.temp.path().join(format!("work/big{n}.txt"));
        std::fs::write(path, "a line of evidence\n".repeat(3000))?;
    }
    let client = fixture.start().await?;
    let run = client.submit("main", "big files").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("read them all"),
        "{report:?}"
    );
    assert!(report.repairs.is_empty(), "{:?}", report.repairs);
    assert_eq!(report.spent.model_calls, 2);
    client.all_rest().await
}

#[tokio::test]
async fn memory_writes_keep_their_place_between_reads() -> TestResult {
    let read = json!({ "path": "note.txt" });
    let batch = many(vec![
        ("read_file", read.clone()),
        ("remember", json!({ "content": "the note names a flower" })),
        ("recall_memory", json!({ "query": "flower" })),
        ("read_file", read),
    ]);
    let script = json!([
        { "role": "user", "contains": "mix", "reply": batch },
        { "role": "tool", "contains": "heliotrope", "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(8, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "mix them").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    let order: Vec<_> = report
        .steps
        .iter()
        .filter_map(|step| step.label.split_whitespace().next())
        .filter(|name| *name != "model")
        .collect();
    assert_eq!(
        order,
        ["read_file", "remember", "recall_memory", "read_file"]
    );
    client.all_rest().await
}

#[tokio::test]
async fn a_rejected_reply_is_counted_as_spent_and_wasted() -> TestResult {
    let script = json!([
        { "times": 1, "reply": reply_with("", 500) },
        { "reply": reply_with("answered", 100) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "a question").await?;
    let spent = client.finished(run).await?.spent;
    assert_eq!((spent.model_calls, spent.tokens), (2, 660));
    assert_eq!((spent.wasted_calls, spent.wasted_tokens), (1, 550));
    client.all_rest().await
}

#[tokio::test]
async fn a_run_waiting_out_a_rate_limit_does_not_hold_up_another() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "limited", "reply": { "transient_error": "slow down" } },
        { "reply": reply("ok") }
    ]);
    let fixture = Fixture::new(Machine::with(1, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    let limited = client.submit("main", "limited").await?;
    client.until(limited, |r| r.spent.model_calls > 0).await?;
    let other = client.submit("sora", "a question").await?;
    client.finished(other).await?;
    let report = client.inspect(limited).await?;
    assert_ne!(report.run.status, RunState::Failed, "{report:?}");
    let report = client.finished(limited).await?;
    assert_eq!(report.run.status, RunState::Failed);
    assert_eq!(report.spent.model_calls, 4);
    client.all_rest().await
}

fn reading_then_failing() -> serde_json::Value {
    json!([
        { "role": "user", "seen": "the user stopped it", "reply": reply("told it was stopped") },
        { "role": "user", "seen": "violet", "reply": reply("saw violet") },
        { "role": "user", "seen": "heliotrope", "reply": reply("saw heliotrope") },
        { "role": "user", "seen": "continue your unfinished task", "reply": reply("saw nothing") },
        { "role": "user", "contains": "read the note",
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": { "terminal_error": "boom" } },
        { "role": "user", "reply": reply("saw nothing") }
    ])
}

async fn answer(client: &Client, agent: &str, text: &str) -> TestResult<String> {
    let run = client.submit(agent, text).await?;
    let report = client.finished(run).await?;
    Ok(report.run.result.or(report.run.error).unwrap_or_default())
}

async fn after_a_failed_read() -> TestResult<(Fixture, Client)> {
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), reading_then_failing())?;
    let client = fixture.start().await?;
    assert_eq!(answer(&client, "main", "read the note").await?, "boom");
    Ok((fixture, client))
}

#[tokio::test]
async fn only_an_explicit_request_continues_unfinished_work() -> TestResult {
    let (_fixture, client) = after_a_failed_read().await?;
    client.agent("sora").await?;
    assert_eq!(answer(&client, "sora", "continue").await?, "saw nothing");
    assert_eq!(answer(&client, "main", "continue").await?, "saw heliotrope");
    assert_eq!(answer(&client, "main", "continue").await?, "saw heliotrope");
    let (_fixture, client) = after_a_failed_read().await?;
    assert_eq!(answer(&client, "main", "hello").await?, "saw nothing");
    assert_eq!(answer(&client, "main", "continue").await?, "saw nothing");
    Ok(())
}

#[tokio::test]
async fn continuing_reads_again_and_respects_permissions() -> TestResult {
    let (fixture, client) = after_a_failed_read().await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "continue").await?, "saw violet");
    let (_fixture, client) = after_a_failed_read().await?;
    client.permit("main", "read_file", Permission::Deny).await?;
    assert_eq!(answer(&client, "main", "continue").await?, "saw nothing");
    Ok(())
}

#[tokio::test]
async fn earlier_answers_are_marked_outdated_or_withheld() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "seen": "heliotrope", "reply": reply("saw heliotrope") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    assert_eq!(
        answer(&client, "main", "and the note?").await?,
        "saw heliotrope"
    );
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "the note again?").await?, "flagged");

    let script = json!([
        { "role": "user", "seen": "heliotrope", "reply": reply("saw heliotrope") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    client.permit("main", "read_file", Permission::Deny).await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw nothing"
    );
    client.new_conversation("main").await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw nothing"
    );
    client
        .permit("main", "read_file", Permission::Allow)
        .await?;
    assert_eq!(
        answer(&client, "main", "what did the note say?").await?,
        "saw heliotrope"
    );
    Ok(())
}

#[tokio::test]
async fn a_stopped_task_and_its_helpers_report_can_be_continued() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "the user stopped it", "contains": "reported: cobalt",
          "reply": reply("has the report") },
        { "role": "user", "contains": "ask sora", "times": 1,
          "reply": calls("delegate", json!({ "agent": "sora", "task": "name a metal" })) },
        { "role": "user", "contains": "name a metal", "reply": reply("cobalt") },
        { "role": "tool", "delay_ms": 60000, "reply": reply("never") },
        { "role": "user", "reply": reply("saw nothing") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client.submit("main", "ask sora").await?;
    client
        .until(run, |r| {
            r.children.iter().any(|c| c.status == RunState::Completed)
                && r.run.status == RunState::Running
        })
        .await?;
    client.call(Request::Cancel { run }).await?;
    client.finished(run).await?;
    assert_eq!(answer(&client, "main", "continue").await?, "has the report");
    Ok(())
}

#[tokio::test]
async fn a_reply_full_of_bad_calls_still_reaches_the_model() -> TestResult {
    let bad: Vec<_> = (0..8)
        .map(|n| {
            json!({ "id": format!("c{n}"), "name": "read_file",
            "arguments": { "path": format!("missing{n}") } })
        })
        .collect();
    let script = json!([
        { "role": "user", "reply": { "response":
            { "finish_reason": "tool_calls", "tool_calls": bad } } },
        { "role": "tool", "reply": reply("recovered") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    assert_eq!(answer(&client, "main", "go").await?, "recovered");
    Ok(())
}

#[tokio::test]
async fn a_task_needing_far_more_than_twenty_turns_runs_to_its_end() -> TestResult {
    let turns = 30;
    let mut rules =
        vec![json!({ "role": "user", "reply": calls("read_file", json!({ "path": "f0.txt" })) })];
    for k in 0..turns {
        let next = if k + 1 == turns {
            reply("read them all")
        } else {
            calls("read_file", json!({ "path": format!("f{}.txt", k + 1) }))
        };
        rules.insert(
            0,
            json!({ "role": "tool", "contains": format!("page {k}."), "reply": next }),
        );
    }
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    for k in 0..turns {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    let run = client.submit("main", "read every page").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("read them all"));
    Ok(())
}

#[tokio::test]
async fn turns_that_learn_nothing_new_stop_the_task_with_a_reason() -> TestResult {
    let script = json!([
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 5 })) },
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 6 })) },
        { "role": "tool", "times": 3, "reply": calls("read_file", json!({ "path": "note.txt", "limit": 7 })) },
        { "reply": calls("read_file", json!({ "path": "note.txt" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client.submit("main", "go around in circles").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.status, RunState::Failed);
    let error = report.run.error.unwrap_or_default();
    assert!(error.contains("found nothing new"), "{error}");
    Ok(())
}

fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

fn budget(calls: u64) -> Budget {
    Budget {
        tokens: 10_000_000,
        calls: Some(calls),
        active_secs: 3600,
        deadline: None,
        helpers: 2,
    }
}

#[tokio::test]
async fn an_objective_keeps_working_while_a_helper_reports_and_finishes_only_with_evidence()
-> TestResult {
    let script = json!([
        { "contains": "[done, evidence d1", "reply": reply("the word is heliotrope, from @sora") },
        { "contains": "Helpers still working", "reply": reply("waiting for @sora") },
        { "contains": "r1 [pending]", "seen": "Report from @sora",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
        { "contains": "r1 [pending]",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "find the word in note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "contains": "find the word in note.txt", "role": "user", "delay_ms": 200, "reply": reply("heliotrope") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client
        .start("main", "find the word", Some(budget(50)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("the word is heliotrope, from @sora")
    );
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.requirements.len(), 1);
    assert_eq!(objective.requirements[0].state, RequirementState::Done);
    assert_eq!(objective.requirements[0].support, Some(Support::Current));
    assert_eq!(objective.active_helpers(), 0);
    assert_eq!(objective.helpers.len(), 1);
    assert!(
        objective.spent.calls >= 5 && objective.spent.tokens > 0,
        "{:?}",
        objective.spent
    );
    Ok(())
}

#[tokio::test]
async fn an_objective_out_of_budget_waits_for_the_user_and_continues_when_raised() -> TestResult {
    let mut rules = vec![json!({ "seen": "page 5.", "reply": reply("all pages read") })];
    for k in (0..5).rev() {
        rules.push(json!({ "seen": format!("page {k}."),
            "reply": calls("read_file", json!({ "path": format!("f{}.txt", k + 1) })) }));
    }
    rules.push(json!({ "reply": calls("read_file", json!({ "path": "f0.txt" })) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    for k in 0..=5 {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    let run = client
        .start("main", "read every page", Some(budget(3)))
        .await?;
    let stopped = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
                && r.run.status == RunState::Waiting
        })
        .await?;
    let objective = stopped.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Budget));
    assert_eq!(objective.spent.calls, 3);
    client.objective(run, ObjectiveAction::Pause).await?;
    client
        .objective(run, ObjectiveAction::Raise { budget: budget(20) })
        .await?;
    let paused = client.inspect(run).await?;
    assert_eq!(
        paused.objective.and_then(|o| o.stop),
        Some(ObjectiveStop::Paused)
    );
    client.objective(run, ObjectiveAction::Resume).await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("all pages read"),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn an_answer_still_in_context_is_rechecked_however_many_came_after_it() -> TestResult {
    let script = json!([
        { "role": "user", "seen": "[outdated", "reply": reply("flagged") },
        { "role": "user", "contains": "read the note", "times": 1,
          "reply": calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "tool", "reply": reply("the note says heliotrope") },
        { "role": "user", "reply": reply("noted") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    answer(&client, "main", "read the note").await?;
    for k in 0..12 {
        assert_eq!(
            answer(&client, "main", &format!("chat {k}")).await?,
            "noted"
        );
    }
    std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
    assert_eq!(answer(&client, "main", "anything new?").await?, "flagged");
    Ok(())
}

#[tokio::test]
async fn an_identical_assignment_reuses_a_report_only_while_what_it_read_is_unchanged() -> TestResult
{
    for change in [false, true] {
        let script = json!([
            { "contains": "[done", "reply": reply("finished") },
            { "contains": "Helpers still working", "reply": reply("waiting") },
            { "seen": "as d2", "contains": "r1 [pending]",
              "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d2"] })) },
            { "seen": "Report from @sora", "contains": "r1 [pending]", "delay_ms": 400,
              "reply": call("d2", "delegate", json!({ "agent": "sora", "task": "Read note.txt" })) },
            { "contains": "r1 [pending]",
              "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "read note.txt" })) },
            { "contains": "No requirements recorded",
              "reply": call("p1", "progress", json!({ "id": "r1", "text": "read it", "state": "pending" })) },
            { "role": "user", "contains": "note.txt", "reply": calls("read_file", json!({ "path": "note.txt" })) },
            { "role": "tool", "reply": reply("it says something") }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client.agent("sora").await?;
        client.allow_delegation("main").await?;
        let run = client
            .start("main", "read the note twice", Some(budget(60)))
            .await?;
        if change {
            client
                .until(run, |r| {
                    r.children.iter().any(|c| c.status == RunState::Completed)
                })
                .await?;
            std::fs::write(fixture.temp.path().join("work/note.txt"), "violet")?;
        }
        let report = client.finished(run).await?;
        assert_eq!(
            report.run.result.as_deref(),
            Some("finished"),
            "change {change}: {report:?}"
        );
        let helpers = report.objective.ok_or("no objective")?.helpers.len();
        assert_eq!(helpers, if change { 2 } else { 1 }, "change: {change}");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "stress: cargo test --release -p runtime --test scheduler thousand -- --ignored --nocapture"]
async fn an_objective_runs_a_thousand_turns_with_a_bounded_prompt() -> TestResult {
    let turns = 1000;
    let mut rules =
        vec![json!({ "seen": format!("page {turns}."), "reply": reply("read the whole book") })];
    for k in (0..turns).rev() {
        rules.push(json!({ "seen": format!("page {k}."),
            "reply": calls("read_file", json!({ "path": format!("p/{}.txt", k + 1) })) }));
    }
    rules.push(json!({ "reply": calls("read_file", json!({ "path": "p/0.txt" })) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    std::fs::create_dir(fixture.temp.path().join("work/p"))?;
    for k in 0..=turns {
        let text = format!("page {k}. {}", "words to fill the page ".repeat(40));
        std::fs::write(fixture.temp.path().join(format!("work/p/{k}.txt")), text)?;
    }
    let client = fixture.start().await?;
    let started = Instant::now();
    let budget = Budget {
        tokens: 100_000_000,
        calls: None,
        active_secs: 3600,
        deadline: None,
        helpers: 1,
    };
    let run = client
        .start("main", "read the book page by page", Some(budget))
        .await?;
    let report = loop {
        let report = client.inspect(run).await?;
        if report.run.status != RunState::Running && report.run.status != RunState::Queued {
            break report;
        }
        if started.elapsed() > Duration::from_secs(600) {
            return Err(format!("unfinished after {} steps", report.steps.len()).into());
        }
        sleep(Duration::from_millis(200)).await;
    };
    assert_eq!(
        report.run.result.as_deref(),
        Some("read the whole book"),
        "{:?}",
        report.run.error
    );
    let lens = |call| {
        client.call(Request::Context {
            run,
            call: Some(call),
        })
    };
    let (Response::Context(middle), Response::Context(last)) =
        (lens(500).await?, lens(turns + 1).await?)
    else {
        return Err("no context".into());
    };
    assert!(
        last.estimated <= last.budget,
        "{} of {}",
        last.estimated,
        last.budget
    );
    assert!(
        last.estimated <= middle.estimated * 3 / 2,
        "{} then {}",
        middle.estimated,
        last.estimated
    );
    eprintln!(
        "1001 calls in {:?}; prompt at call 500 {} tokens, at call 1001 {} of {}",
        started.elapsed(),
        middle.estimated,
        last.estimated,
        last.budget
    );
    Ok(())
}

#[tokio::test]
async fn helpers_working_at_once_never_spend_past_the_shared_budget() -> TestResult {
    let mut rules = vec![
        json!({ "contains": "Helpers still working", "reply": reply("waiting") }),
        json!({ "contains": "No requirements recorded", "reply": { "response": {
            "finish_reason": "tool_calls", "tool_calls": (0..4).map(|k| json!({
                "id": format!("d{k}"), "name": "delegate",
                "arguments": { "agent": format!("h{k}"), "task": format!("survey part {k}") } })).collect::<Vec<_>>() } } }),
    ];
    for k in (0..40).rev() {
        rules.push(json!({ "seen": format!("page {k}."), "delay_ms": 20,
            "reply": calls("read_file", json!({ "path": format!("f{}.txt", k + 1) })) }));
    }
    rules.push(json!({ "contains": "survey part", "reply": calls("read_file", json!({ "path": "f0.txt" })) }));
    let fixture = Fixture::new(Machine::with(8, 8 * GIB), json!(rules))?;
    for k in 0..=40 {
        std::fs::write(
            fixture.temp.path().join(format!("work/f{k}.txt")),
            format!("page {k}."),
        )?;
    }
    let client = fixture.start().await?;
    for k in 0..4 {
        client.agent(&format!("h{k}")).await?;
    }
    client.allow_delegation("main").await?;
    let mut limited = budget(12);
    limited.helpers = 4;
    let run = client
        .start("main", "survey everything", Some(limited))
        .await?;
    let report = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
        })
        .await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Budget));
    sleep(Duration::from_millis(300)).await;
    let settled = client.inspect(run).await?.objective.ok_or("no objective")?;
    assert_eq!(settled.spent.calls, 12, "{:?}", settled.spent);
    assert!(settled.helpers.len() == 4);
    Ok(())
}

#[tokio::test]
async fn an_objective_interrupted_while_its_helper_works_finishes_once_after_restart() -> TestResult
{
    let script = json!([
        { "contains": "[done, evidence d1", "reply": reply("done after restart") },
        { "contains": "Helpers still working", "reply": reply("waiting") },
        { "contains": "r1 [pending]", "seen": "Report from @sora",
          "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
        { "contains": "r1 [pending]",
          "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "find the word in note.txt" })) },
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "find the word", "state": "pending" })) },
        { "contains": "find the word in note.txt", "role": "user", "delay_ms": 400, "reply": reply("heliotrope") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.allow_delegation("main").await?;
    let run = client
        .start("main", "find the word", Some(budget(50)))
        .await?;
    client
        .until(run, |r| {
            r.children.iter().any(|c| c.status == RunState::Running)
        })
        .await?;
    client.runtime.shutdown().await;
    drop(client);
    let client = fixture.start().await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("done after restart"),
        "{report:?}"
    );
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(objective.helpers.len(), 1, "the helper ran once");
    assert_eq!(objective.requirements[0].support, Some(Support::Current));
    Ok(())
}

#[tokio::test]
async fn an_objective_may_think_for_many_turns_but_not_repeat_itself_forever() -> TestResult {
    let thoughts = [
        "First I compare the storage options against the latency goal.",
        "Second, the write amplification of each engine matters most here.",
        "Third, recovery time after a crash favours the journal approach.",
        "Fourth, memory overhead rules out keeping every index resident.",
        "Fifth, the operational burden of compaction tuning is a real cost.",
        "Sixth, licensing of the embedded engines is acceptable for both.",
        "Seventh, benchmarks from the notes show steady tail latency.",
        "Eighth, the remaining question is how backups interact with snapshots.",
        "Ninth, snapshot isolation answers that question without extra locks.",
        "Tenth, I now have enough to conclude.",
    ];
    let mut rules = vec![
        json!({ "contains": "[done", "reply": reply("SQLite fits") }),
        json!({ "contains": "No requirements recorded",
                "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) }),
    ];
    for thought in thoughts {
        rules.push(json!({ "contains": "r1 [pending]", "times": 1, "reply": reply(thought) }));
    }
    rules.push(json!({ "contains": "r1 [pending]",
        "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "note": "reasoned from the notes" })) }));
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), json!(rules))?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "pick a storage engine", Some(budget(60)))
        .await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("SQLite fits"),
        "{:?}",
        report.run.error
    );

    let stuck = json!([
        { "contains": "No requirements recorded",
          "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) },
        { "contains": "r1 [pending]", "reply": reply("I am still thinking about the answer.") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), stuck)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "pick a storage engine", Some(budget(60)))
        .await?;
    let stopped = client
        .until(run, |r| {
            r.objective.as_ref().is_some_and(|o| o.stop.is_some())
        })
        .await?;
    let objective = stopped.objective.ok_or("no objective")?;
    assert_eq!(objective.stop, Some(ObjectiveStop::Stalled));
    assert!(
        objective
            .stop_detail
            .is_some_and(|d| d.contains("repeated"))
    );
    assert!(objective.spent.calls < 10, "{:?}", objective.spent);
    Ok(())
}
