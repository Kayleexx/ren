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
