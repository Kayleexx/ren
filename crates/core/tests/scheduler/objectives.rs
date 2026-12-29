mod endings;

mod helpers;

mod requirements;

mod kept;

mod outside;

mod redo;

use super::*;

#[tokio::test]
async fn an_objective_keeps_working_while_a_helper_reports_and_finishes_only_with_evidence()
-> TestResult {
    let script = json!([
        { "contains": "[done, evidenced", "reply": reply("the word is heliotrope, from @sora") },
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
        assert_eq!(helpers > 1, change, "{helpers} helpers");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "stress: cargo test --release -p runtime --test scheduler thousand -- --ignored --nocapture"]
async fn an_objective_runs_a_thousand_turns_with_a_bounded_prompt() -> TestResult {
    let turns: usize = std::env::var("REN_STRESS_TURNS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(1000);
    let settled: usize = std::env::var("REN_STRESS_REQUIREMENTS")
        .ok()
        .and_then(|t| t.parse().ok())
        .unwrap_or(0);
    let read = |k: usize| calls("read_file", json!({ "path": format!("p/{k}.txt") }));
    let mut rules =
        vec![json!({ "seen": format!("page {turns}."), "reply": reply("read the whole book") })];
    for k in (0..turns).rev() {
        let mut next = read(k + 1);
        if k < settled {
            let done = json!({ "updates": [{ "id": format!("r{k}"), "state": "done",
                "evidence": [format!("page {k}. words to fill")], "note": format!("page {k} read") }] });
            next["response"]["tool_calls"]
                .as_array_mut()
                .ok_or("no calls")?
                .insert(
                    0,
                    json!({ "id": format!("s{k}"), "name": "progress", "arguments": done }),
                );
        }
        rules.push(json!({ "seen": format!("page {k}."), "reply": next }));
    }
    if settled > 0 {
        let all: Vec<serde_json::Value> = (0..settled)
            .map(|k| json!({ "id": format!("r{k}"), "text": format!("page {k} is read"), "state": "pending" }))
            .collect();
        rules.push(json!({ "contains": "No requirements recorded",
            "reply": calls("progress", json!({ "updates": all })) }));
    }
    rules.push(json!({ "reply": read(0) }));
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
        review: false,
        grows: false,
        edits: false,
    };
    let run = client
        .start("main", "read the book page by page", Some(budget))
        .await?;
    let mut marks = vec![(Duration::ZERO, 0)];
    let report = loop {
        let report = client.inspect(run).await?;
        let calls = report
            .objective
            .as_ref()
            .map_or(0, |o| o.spent.calls as usize);
        marks.push((started.elapsed(), calls));
        if report.run.status != RunState::Running && report.run.status != RunState::Queued {
            break report;
        }
        if started.elapsed() > Duration::from_secs(3600) {
            return Err(format!("unfinished after {calls} calls").into());
        }
        sleep(Duration::from_secs(1)).await;
    };
    for pair in marks.windows(2).step_by((marks.len() / 10).max(1)) {
        let ((t0, c0), (t1, c1)) = (pair[0], pair[1]);
        if c1 > c0 {
            let each = (t1 - t0).as_secs_f64() * 1000.0 / (c1 - c0) as f64;
            eprintln!("calls {c0:>6}..{c1:<6} {each:>7.2} ms per call");
        }
    }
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
        (lens(turns as u32 / 2).await?, lens(turns as u32 + 1).await?)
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
        "{} calls in {:?}; prompt at the middle call {} tokens, at the last {} of {}",
        turns + 1,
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
        { "contains": "[done, evidenced", "reply": reply("done after restart") },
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
        json!({ "contains": "[unchecked", "reply": reply("SQLite fits") }),
        json!({ "contains": "No requirements recorded",
                "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) }),
    ];
    for thought in thoughts {
        rules.push(json!({ "contains": "r1 [pending]", "times": 1, "reply": reply(thought) }));
    }
    rules.push(json!({ "contains": "r1 [pending]",
        "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["none"], "note": "reasoned from the notes" })) }));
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

fn call(id: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
}

pub(super) fn budget(calls: u64) -> Budget {
    Budget {
        tokens: 10_000_000,
        calls: Some(calls),
        active_secs: 3600,
        deadline: None,
        helpers: 2,
        review: false,
        grows: false,
        edits: false,
    }
}

fn done(id: &str) -> serde_json::Value {
    json!({ "id": id, "state": "done", "evidence": ["none"], "note": "judged" })
}

fn pending(id: &str, after: &[&str]) -> serde_json::Value {
    json!({ "id": id, "text": format!("part {id}"), "state": "pending", "after": after })
}

fn requirement<'a>(view: &'a ObjectiveView, id: &str) -> TestResult<&'a RequirementView> {
    Ok(view
        .requirements
        .iter()
        .find(|r| r.id == id)
        .ok_or("no such requirement")?)
}

async fn checked(client: &Client, run: RunId) -> TestResult<KeptView> {
    let request = Request::Check {
        workspace: client.workspace,
        run: Some(run),
    };
    match client.call(request).await? {
        Response::Kept(mut views) => views.pop().ok_or_else(|| "nothing is kept".into()),
        other => Err(format!("{other:?}").into()),
    }
}

async fn broken(client: &Client, wanted: usize) -> TestResult<Vec<protocol::BrokenView>> {
    for _ in 0..200 {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if view.broken.len() == wanted {
            return Ok(view.broken);
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err(format!("never saw {wanted} broken results").into())
}

async fn marked(client: &Client, run: protocol::RunId) -> Result<bool, Box<dyn std::error::Error>> {
    let Response::Report(report) = client.call(Request::Inspect { run }).await? else {
        return Err("no report".into());
    };
    Ok(report.run.outdated)
}

async fn unfinished(client: &Client) -> Result<Vec<usize>, Box<dyn std::error::Error>> {
    let request = Request::Conversation {
        workspace: client.workspace,
        agent: protocol::AgentName::main(),
    };
    let Response::Conversation(messages) = client.call(request).await? else {
        return Err("no conversation".into());
    };
    Ok(messages
        .into_iter()
        .find(|message| !message.tools.is_empty())
        .ok_or("no step")?
        .unfinished)
}

async fn first_question(
    client: &Client,
) -> Result<protocol::ApprovalView, Box<dyn std::error::Error>> {
    for _ in 0..200 {
        let request = Request::Activity {
            workspace: client.workspace,
            after: protocol::EventCursor::START,
        };
        let Response::Activity(view) = client.call(request).await? else {
            return Err("no activity".into());
        };
        if let Some(asked) = view.approvals.first() {
            return Ok(asked.clone());
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Err("nothing was asked".into())
}

fn site() -> Result<String, std::io::Error> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let own = base.clone();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            let (status, kind, extra, body) = if request.contains("/search") {
                let results = json!({ "results": [
                    { "url": format!("{own}/release"), "title": "Release", "content": "newest" },
                    { "url": format!("{own}/moved"), "title": "Moved", "content": "old" }
                ] });
                ("200 OK", "application/json", "", results.to_string())
            } else if request.contains("/release") {
                let page = "<p>release heliotrope 4.2</p><a href='http://127.0.0.1:1/a'>x</a>";
                ("200 OK", "text/html", "", page.to_owned())
            } else {
                let moved = "Location: http://127.0.0.1:1/private\r\n";
                ("302 Found", "text/plain", moved, String::new())
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok(base)
}

fn served(
    page: std::sync::Arc<std::sync::Mutex<Option<&'static str>>>,
) -> Result<String, std::io::Error> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            let body = page.lock().ok().and_then(|page| *page);
            let status = if body.is_some() {
                "200 OK"
            } else {
                "404 Not Found"
            };
            let body = body.unwrap_or_default();
            let _ = write!(
                stream,
                "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok(base)
}

#[tokio::test]
async fn a_limit_grows_only_while_parts_are_being_finished() -> TestResult {
    let part = |id: &str, state: &str| {
        json!({ "id": id, "text": format!("part {id}"), "state": state,
                "evidence": ["heliotrope"] })
    };
    let steps = json!([
        call("a", "read_file", json!({ "path": "note.txt" })),
        call(
            "b",
            "progress",
            json!({ "updates": [part("r1", "done"),
            { "id": "r2", "text": "part r2", "state": "pending" }] })
        ),
        call("c", "progress", json!({ "updates": [part("r2", "done")] })),
        reply("both done")
    ]);
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let script = steps.as_array().into_iter().flatten().map(once).collect();
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), serde_json::Value::Array(script))?;
    let client = fixture.start().await?;
    let growing = Budget {
        grows: true,
        edits: false,
        ..budget(2)
    };
    let run = client.start("main", "two parts", Some(growing)).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    assert_eq!(
        report.run.status,
        RunState::Completed,
        "{:?}",
        objective.stop
    );
    assert_eq!(objective.budget.calls, Some(4));

    let script = json!([{ "reply": call("x", "calculate", json!({ "expression": "1+1" })) }]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let growing = Budget {
        grows: true,
        edits: false,
        ..budget(2)
    };
    let run = client.start("main", "going nowhere", Some(growing)).await?;
    let stopped = loop {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let Response::Report(report) = client.call(Request::Inspect { run }).await? else {
            return Err("no report".into());
        };
        if let Some(objective) = report.objective.filter(|o| o.stop.is_some()) {
            break objective;
        }
    };
    assert_eq!(stopped.budget.calls, Some(2));
    Ok(())
}

#[tokio::test]
async fn a_goal_that_stalls_on_its_last_step_says_it_used_its_budget() -> TestResult {
    let stuck = || {
        json!([
            { "contains": "No requirements recorded",
              "reply": call("p1", "progress", json!({ "id": "r1", "text": "decide", "state": "pending" })) },
            { "contains": "r1 [pending]", "reply": reply("I am still thinking about the answer.") }
        ])
    };
    let mut steps = 60;
    let mut stops = Vec::new();
    for _ in 0..2 {
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), stuck())?;
        let client = fixture.start().await?;
        let run = client
            .start("main", "pick a storage engine", Some(budget(steps)))
            .await?;
        let report = client
            .until(run, |r| {
                r.objective.as_ref().is_some_and(|o| o.stop.is_some())
            })
            .await?;
        let objective = report.objective.ok_or("no objective")?;
        steps = objective.spent.calls;
        stops.push(objective.stop);
    }
    assert_eq!(
        stops,
        [Some(ObjectiveStop::Stalled), Some(ObjectiveStop::Budget)]
    );
    Ok(())
}
