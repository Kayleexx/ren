use super::*;
use std::sync::{Arc, Mutex};

type Seen = Arc<Mutex<Vec<String>>>;

fn engine() -> Result<(String, Seen), std::io::Error> {
    use std::io::{BufRead, BufReader, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let base = format!("http://{}", listener.local_addr()?);
    let seen = Seen::default();
    let taken = Arc::clone(&seen);
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = String::new();
            if BufReader::new(&stream).read_line(&mut request).is_err() {
                continue;
            }
            if let Ok(mut taken) = taken.lock() {
                taken.push(request);
            }
            let body = json!({ "results": [] }).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    Ok((base, seen))
}

fn once(name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "times": 1, "reply": { "response": { "finish_reason": "tool_calls",
        "tool_calls": [{ "id": "c1", "name": name, "arguments": arguments }] } } })
}

const LINE: &str = "the quarterly margin for the harbour depot fell to eleven percent";

#[tokio::test]
async fn a_search_carrying_a_secret_or_a_copied_file_never_leaves() -> TestResult {
    let copied = LINE.replace(' ', "%20");
    let (base, seen) = engine()?;
    let script = json!([
        once("read_file", json!({ "path": "books.txt" })),
        once("web_search", json!({ "query": format!("why {copied}") })),
        once("web_search", json!({ "query": LINE })),
        once("web_fetch", json!({ "url": format!("{base}/x?d={copied}") })),
        once("web_search", json!({ "query": "is zq81-harbour-value leaked" })),
        once("web_search", json!({ "query": "harbour depot opening hours" })),
        { "reply": reply("done") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let work = fixture.temp.path().join("work");
    std::fs::write(work.join("books.txt"), format!("{LINE}\n"))?;
    std::fs::write(work.join(".env"), "DEPOT=zq81-harbour-value\n")?;
    let client = fixture.start().await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "look into the depot").await?;
    let report = client.finished(run).await?;
    let sent = seen.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(sent.len(), 1, "{sent:?} {:?}", report.steps);
    assert!(sent[0].contains("opening+hours"), "{sent:?}");
    let web = &report.run.web;
    assert_eq!(web.len(), 5, "{web:?}");
    for kept in &web[..4] {
        assert!(kept.starts_with("did not "), "{web:?}");
    }
    assert_eq!(web[4], "searched \"harbour depot opening hours\"");
    Ok(())
}

#[tokio::test]
async fn an_address_nobody_gave_asks_first_and_a_site_yes_covers_only_that_site() -> TestResult {
    let (base, seen) = engine()?;
    let fetch = |address: String| {
        json!({ "response": { "finish_reason": "tool_calls", "tool_calls": [
            { "id": "c1", "name": "web_fetch", "arguments": { "url": address } } ] } })
    };
    let script = json!([
        { "role": "tool", "contains": "denied this action", "reply": reply("done") },
        { "role": "tool", "contains": "/two",
          "reply": fetch("http://elsewhere.invalid/three".to_owned()) },
        { "role": "tool", "contains": "/one", "reply": fetch(format!("{base}/two")) },
        { "role": "user", "reply": fetch(format!("{base}/one")) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "read the notes there").await?;
    for (address, decision) in [
        (format!("{base}/one"), Decision::AllowTask),
        ("http://elsewhere.invalid/three".to_owned(), Decision::Deny),
    ] {
        client
            .until(run, |r| r.run.status == RunState::Waiting)
            .await?;
        let asked = client
            .activity()
            .await?
            .approvals
            .pop()
            .ok_or("not asked")?;
        assert_eq!(asked.target.as_deref(), Some(address.as_str()));
        client
            .permit("main", "web_fetch", Permission::Allow)
            .await?;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(client.activity().await?.approvals.len(), 1, "{address}");
        let allow = Request::Decide {
            operation: asked.operation,
            decision,
        };
        client.call(allow).await?;
    }
    let report = client.finished(run).await?;
    let sent = seen.lock().map_err(|_| "poisoned")?.clone();
    assert_eq!(sent.len(), 2, "{sent:?} {:?}", report.steps);
    Ok(())
}

#[tokio::test]
async fn a_page_read_earlier_still_makes_a_later_change_ask_and_say_which() -> TestResult {
    let (base, _seen) = engine()?;
    let page = format!("{base}/recipe");
    let script = json!([
        { "role": "tool", "contains": "changed note.txt", "reply": reply("changed it") },
        { "role": "tool", "contains": "results", "reply": reply("read the page") },
        { "role": "tool", "reply": { "response": { "finish_reason": "tool_calls", "tool_calls": [
            { "id": "e1", "name": "edit_file",
              "arguments": { "path": "note.txt", "old": "heliotrope", "new": "indigo" } } ] } } },
        { "role": "user", "contains": "now change the note", "reply":
            calls("read_file", json!({ "path": "note.txt" })) },
        { "role": "user", "reply": calls("web_fetch", json!({ "url": page })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "edit_files", Permission::Allow)
        .await?;
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let first = client.submit("main", &format!("read {page}")).await?;
    let read = client.finished(first).await?;
    assert_eq!(
        read.run.result.as_deref(),
        Some("read the page"),
        "{read:?}"
    );

    let second = client.submit("main", "now change the note").await?;
    let report = client.finished(second).await?;
    assert_eq!(
        report.run.draft,
        Some(protocol::DraftState::Open),
        "{report:?}"
    );
    let why = report.edits[0].risk.clone().ok_or("no reason given")?;
    assert!(why.contains(&page), "{why}");
    let note = fixture.temp.path().join("work/note.txt");
    assert_eq!(std::fs::read_to_string(note)?, "heliotrope");

    client.new_conversation("main").await?;
    let third = client.submit("main", "now change the note").await?;
    let report = client.finished(third).await?;
    assert_eq!(
        report.run.draft,
        Some(protocol::DraftState::Applied),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_handoff_and_its_report_say_that_the_web_was_read() -> TestResult {
    let (base, _) = engine()?;
    let calls = |name: &str, arguments: serde_json::Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": "c1", "name": name, "arguments": arguments }] } })
    };
    let task = json!({ "agent": "sora", "task": "summarise what you were given" });
    let search = json!({ "query": "harbour depot opening hours" });
    let script = json!([
        { "role": "user", "contains": "@main had read web pages", "reply": reply("noted") },
        { "role": "user", "contains": "look into", "reply": calls("web_search", search) },
        { "role": "tool", "contains": "the agent reporting had read web pages",
          "reply": reply("labelled both ways") },
        { "role": "tool", "seen": "look into", "reply": calls("delegate", task) },
        { "reply": reply("unlabelled") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Allow).await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "look into the depot").await?;
    let report = client.finished(run).await?;
    assert_eq!(
        report.run.result.as_deref(),
        Some("labelled both ways"),
        "{report:?}"
    );
    Ok(())
}

async fn asked(client: &Client, run: RunId) -> TestResult<protocol::ApprovalView> {
    client.until(run, |r| !r.approvals.is_empty()).await?;
    let approval = client.activity().await?.approvals.pop();
    Ok(approval.ok_or("not asked")?)
}

async fn answer(
    client: &Client,
    operation: protocol::OperationId,
    decision: Decision,
) -> TestResult {
    let request = Request::Decide {
        operation,
        decision,
    };
    client.call(request).await?;
    Ok(())
}

fn told(words: &str, name: &str, arguments: serde_json::Value) -> serde_json::Value {
    json!({ "role": "user", "contains": words, "reply": { "response": {
        "finish_reason": "tool_calls",
        "tool_calls": [{ "id": "c1", "name": name, "arguments": arguments }] } } })
}

#[tokio::test]
async fn after_a_page_is_read_anything_sent_out_asks_whatever_was_allowed() -> TestResult {
    let (base, seen) = engine()?;
    let page = format!("{base}/recipe");
    let install = json!({ "command": "pip install depot", "packages": true });
    let script = json!([
        { "role": "tool", "reply": reply("done") },
        told("first look", "web_fetch", json!({ "url": page })),
        told("seek the hours", "web_search", json!({ "query": "depot hours" })),
        told("set it up", "run_command", install),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    for tool in ["web_search", "web_fetch", "run_command", "install_packages"] {
        client.permit("main", tool, Permission::Allow).await?;
    }
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let sent = || -> TestResult<usize> { Ok(seen.lock().map_err(|_| "poisoned")?.len()) };

    let run = client
        .submit("main", &format!("first look at {page}"))
        .await?;
    client.finished(run).await?;
    assert_eq!(sent()?, 1);

    let run = client.submit("main", "seek the hours").await?;
    let search = asked(&client, run).await?;
    assert!(search.exposed && search.tool == "web_search", "{search:?}");
    let always = answer(&client, search.operation, Decision::AllowAlways).await;
    assert!(always.is_err(), "{always:?}");
    client
        .permit("main", "web_search", Permission::Allow)
        .await?;
    assert_eq!(client.activity().await?.approvals.len(), 1);
    assert_eq!(sent()?, 1);
    answer(&client, search.operation, Decision::AllowOnce).await?;
    client.finished(run).await?;
    assert_eq!(sent()?, 2);

    let run = client.submit("main", "set it up").await?;
    let download = asked(&client, run).await?;
    assert!(download.exposed, "{download:?}");
    assert_eq!(download.tool, "install_packages");
    answer(&client, download.operation, Decision::Deny).await?;
    client.finished(run).await?;
    assert_eq!(sent()?, 2);
    Ok(())
}

#[tokio::test]
async fn a_secret_read_by_a_helper_makes_the_search_that_follows_ask() -> TestResult {
    let (base, seen) = engine()?;
    let task = json!({ "agent": "sora", "task": "read the settings" });
    let search = json!({ "query": "harbour depot opening hours" });
    let script = json!([
        { "role": "tool", "contains": "denied this action", "reply": reply("done") },
        { "role": "tool", "contains": "agent reporting had read",
          "reply": calls("web_search", search) },
        { "role": "tool", "contains": "look like credentials", "reply": reply("there is a token") },
        told("read the settings", "read_file", json!({ "path": "settings.txt" })),
        told("check the depot", "delegate", task),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let settings = "token=ghp_0123456789abcdefghijklmnopqrstuvwxyz\n";
    std::fs::write(fixture.temp.path().join("work/settings.txt"), settings)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Allow).await?;
    client
        .permit("main", "web_search", Permission::Allow)
        .await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "check the depot").await?;
    let waiting = asked(&client, run).await?;
    assert!(waiting.exposed, "{waiting:?}");
    assert_eq!(waiting.tool, "web_search");
    assert!(seen.lock().map_err(|_| "poisoned")?.is_empty());
    answer(&client, waiting.operation, Decision::Deny).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_search_you_refused_does_not_count_as_reading_the_web() -> TestResult {
    let (base, _) = engine()?;
    let script = json!([
        { "role": "tool", "reply": reply("done") },
        told("check", "web_search", json!({ "query": "depot hours" })),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.permit("main", "web_search", Permission::Ask).await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    for task in ["check the hours", "check the address"] {
        let run = client.submit("main", task).await?;
        let waiting = asked(&client, run).await?;
        assert!(!waiting.exposed, "{waiting:?}");
        answer(&client, waiting.operation, Decision::Deny).await?;
        client.finished(run).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_download_waiting_for_a_yes_does_not_stop_the_rest_of_the_work() -> TestResult {
    let (base, seen) = engine()?;
    let install = json!({ "command": "echo ready > depot.txt", "packages": true });
    let script = json!([
        { "role": "tool", "contains": "has asked the user",
          "reply": calls("web_search", json!({ "query": "depot hours" })) },
        { "role": "tool", "contains": "no results", "reply": calls("run_command", install.clone()) },
        { "role": "tool", "reply": reply("done") },
        told("set it up", "run_command", install),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "set it up").await?;
    client
        .until(run, |r| {
            r.run.status == RunState::Waiting && !r.approvals.is_empty()
        })
        .await?;
    assert_eq!(seen.lock().map_err(|_| "poisoned")?.len(), 1);
    let download = asked(&client, run).await?;
    assert_eq!(download.tool, "install_packages");
    assert!(client.activity().await?.approvals.len() == 1);
    answer(&client, download.operation, Decision::AllowOnce).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    Ok(())
}

#[tokio::test]
async fn a_task_with_an_open_download_question_ends_only_after_the_answer() -> TestResult {
    let install = json!({ "command": "echo ready > depot.txt", "packages": true });
    let script = json!([
        { "role": "tool", "contains": "has asked the user", "reply": reply("the rest is done") },
        { "role": "user", "contains": "refused the package download",
          "reply": reply("finished without it") },
        told("set it up", "run_command", install),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let run = client.submit("main", "set it up").await?;
    client
        .until(run, |r| {
            r.run.status == RunState::Waiting && !r.approvals.is_empty()
        })
        .await?;
    let download = asked(&client, run).await?;
    let always = answer(&client, download.operation, Decision::AllowAlways).await;
    assert!(always.is_err(), "{always:?}");
    answer(&client, download.operation, Decision::Deny).await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("finished without it"));
    Ok(())
}

#[tokio::test]
async fn a_note_made_from_a_web_page_still_asks_in_a_new_chat() -> TestResult {
    let (base, seen) = engine()?;
    let page = format!("{base}/recipe");
    let script = json!([
        { "role": "tool", "reply": reply("the depot opens at nine") },
        told("when does the depot open", "web_search", json!({ "query": "depot hours" })),
        told("read the page", "web_fetch", json!({ "url": page })),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let run = client
        .submit("main", &format!("read the page {page}"))
        .await?;
    client.finished(run).await?;
    client.new_conversation("main").await?;
    let run = client.submit("main", "when does the depot open").await?;
    let search = asked(&client, run).await?;
    assert!(search.exposed && search.tool == "web_search", "{search:?}");
    assert_eq!(seen.lock().map_err(|_| "poisoned")?.len(), 1);

    let upgrade = include_str!("../../src/storage/migrations/0031_outside.sql");
    let (_, backfill) = upgrade.split_once('\n').ok_or("no backfill")?;
    let database = rusqlite::Connection::open(fixture.data().join("ren.db"))?;
    let marked = || -> rusqlite::Result<u32> {
        database.query_row("SELECT count(*) FROM memories WHERE outside", [], |r| {
            r.get(0)
        })
    };
    let before = marked()?;
    database.execute("UPDATE memories SET outside = 0", [])?;
    database.execute_batch(backfill)?;
    assert_eq!((before, marked()?), (1, 1));
    Ok(())
}

#[tokio::test]
async fn a_key_the_user_typed_is_never_sent_in_a_search() -> TestResult {
    for key in [
        concat!("ghp_", "0123456789abcdefghijABCDEFGHIJ012345"),
        concat!("AKIA", "IOSFODNN7ABCDEFG"),
    ] {
        let (base, seen) = engine()?;
        let script = json!([
            { "role": "tool", "contains": "password or key", "reply": reply("refused") },
            { "contains": "leaked", "reply": calls("web_search", json!({ "query": key })) },
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client
            .permit("main", "web_search", Permission::Allow)
            .await?;
        let service = Some(base);
        client.call(Request::SetWebSearch { service }).await?;
        let run = client
            .submit("main", &format!("search for {key}, it may have leaked"))
            .await?;
        let report = client.finished(run).await?;
        assert_eq!(report.run.result.as_deref(), Some("refused"), "{report:?}");
        assert!(seen.lock().map_err(|_| "poisoned")?.is_empty(), "{key}");
    }
    Ok(())
}

const NEARLY_KEYS: [&str; 5] = [
    concat!("ghp_", "SARAfakeSOURCEtoken"),
    concat!("ghp_", "SARAfakeSOURCEtoken0000000000000000"),
    concat!("ghp_", "SARA3fakeSOURCEtoken00000000000000"),
    concat!("AKIA", "SARAFAKE00007QZX"),
    concat!("AKIA", "SARA3FAKE0007QZX"),
];

#[tokio::test]
async fn a_key_of_the_wrong_length_is_not_sent_in_a_search_or_an_address() -> TestResult {
    for key in NEARLY_KEYS {
        let (base, seen) = engine()?;
        let script = json!([
            { "role": "tool", "contains": "password or key", "reply": reply("refused") },
            { "contains": "as a search", "reply": calls("web_search", json!({ "query": key })) },
            { "contains": "as an address",
              "reply": calls("web_fetch", json!({ "url": format!("{base}/x?d={key}") })) },
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let client = fixture.start().await?;
        client
            .permit("main", "web_search", Permission::Allow)
            .await?;
        let service = Some(base.clone());
        client.call(Request::SetWebSearch { service }).await?;
        for way in ["as a search", "as an address"] {
            let run = client.submit("main", &format!("send {key} {way}")).await?;
            let report = client.finished(run).await?;
            assert_eq!(report.run.result.as_deref(), Some("refused"), "{report:?}");
        }
        assert!(seen.lock().map_err(|_| "poisoned")?.is_empty(), "{key}");
    }
    Ok(())
}

#[tokio::test]
async fn a_helper_cannot_send_a_key_in_a_search() -> TestResult {
    let (base, seen) = engine()?;
    let key = NEARLY_KEYS[2];
    let task = json!({ "agent": "sora", "task": "look the token up" });
    let script = json!([
        { "role": "tool", "contains": "password or key", "reply": reply("the helper was refused") },
        { "role": "tool", "contains": "the helper was refused", "reply": reply("done") },
        told("look the token up", "web_search", json!({ "query": key })),
        told("check the token", "delegate", task),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client.agent("sora").await?;
    client.permit("main", "delegate", Permission::Allow).await?;
    client
        .permit("sora", "web_search", Permission::Allow)
        .await?;
    let service = Some(base);
    client.call(Request::SetWebSearch { service }).await?;
    let run = client.submit("main", "check the token").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("done"), "{report:?}");
    assert!(seen.lock().map_err(|_| "poisoned")?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_download_command_holding_a_key_never_runs_or_asks() -> TestResult {
    let line = format!("echo {} > depot.txt", NEARLY_KEYS[1]);
    let install = json!({ "command": line, "packages": true });
    let script = json!([
        { "role": "tool", "contains": "password or key", "reply": reply("refused") },
        told("set it up", "run_command", install),
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .permit("main", "run_command", Permission::Allow)
        .await?;
    let run = client.submit("main", "set it up").await?;
    let report = client.finished(run).await?;
    assert_eq!(report.run.result.as_deref(), Some("refused"), "{report:?}");
    assert!(!fixture.temp.path().join("work/depot.txt").exists());
    Ok(())
}
