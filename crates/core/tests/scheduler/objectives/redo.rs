use super::*;

#[tokio::test]
async fn a_cited_page_is_rechecked_and_noticed_when_it_changes() -> TestResult {
    let page = std::sync::Arc::new(std::sync::Mutex::new(Some("release 4.2")));
    let base = served(std::sync::Arc::clone(&page))?;
    let script = json!([
        { "seen": "recorded r1", "reply": reply("it is 4.2") },
        { "seen": "release 4.2", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the release", "state": "done",
              "evidence": ["release 4.2"] } ] })) },
        { "reply": call("p1", "web_fetch", json!({ "url": format!("{base}/release") })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(2));
    let service = Some(base.clone());
    client.call(Request::SetWebSearch { service }).await?;
    let task = format!("what does {base}/release say");
    let run = client.start("main", &task, Some(budget(8))).await?;
    client.finished(run).await?;
    broken(&client, 0).await?;
    let set = |next: Option<&'static str>| -> TestResult {
        *page.lock().map_err(|_| "poisoned")? = next;
        Ok(())
    };
    set(Some("release 4.2 and new adverts"))?;
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    broken(&client, 0).await?;
    set(Some("release 5.0"))?;
    broken(&client, 1).await?;
    set(Some("release 4.2"))?;
    broken(&client, 0).await?;
    set(None)?;
    let request = || Request::Check {
        workspace: client.workspace,
        run: Some(run),
    };
    client.call(request()).await?;
    broken(&client, 0).await?;
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    client.call(request()).await?;
    broken(&client, 1).await?;
    Ok(())
}

#[tokio::test]
async fn a_redone_result_replaces_the_broken_one() -> TestResult {
    let turn = |id: &str, quote: &str| {
        json!([
            call(
                &format!("{id}a"),
                "read_file",
                json!({ "path": "note.txt" })
            ),
            call(
                &format!("{id}b"),
                "progress",
                json!({ "updates": [
                { "id": "r1", "text": "the word", "state": "done", "evidence": [quote] } ] })
            ),
            reply(quote)
        ])
    };
    let (first, second) = (turn("x", "heliotrope"), turn("y", "vermilion"));
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let steps = first.as_array().into_iter().chain(second.as_array());
    let script = serde_json::Value::Array(steps.flatten().map(once).collect());
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    let again = "what is the word\n\nNo longer true, check again: the word";
    let redo = client.start("main", again, Some(budget(8))).await?;
    client.finished(redo).await?;
    broken(&client, 0).await?;
    let all = Request::Check {
        workspace: client.workspace,
        run: None,
    };
    let Response::Kept(kept) = client.call(all).await? else {
        return Err("no kept list".into());
    };
    assert_eq!(kept.iter().map(|k| k.run).collect::<Vec<_>>(), [redo]);
    Ok(())
}

#[tokio::test]
async fn a_result_left_to_itself_redoes_once_and_stays_on() -> TestResult {
    let turn = |id: &str, quote: &str| {
        json!([
            call(
                &format!("{id}a"),
                "read_file",
                json!({ "path": "note.txt" })
            ),
            call(
                &format!("{id}b"),
                "progress",
                json!({ "updates": [
                { "id": "r1", "text": "the word", "state": "done", "evidence": [quote] } ] })
            ),
            reply(quote)
        ])
    };
    let (first, second) = (turn("x", "heliotrope"), turn("y", "vermilion"));
    let once = |reply: &serde_json::Value| json!({ "times": 1, "reply": reply });
    let steps = first.as_array().into_iter().chain(second.as_array());
    let script = serde_json::Value::Array(steps.flatten().map(once).collect());
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(6));
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    client.call(Request::Auto { run, on: true }).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    broken(&client, 0).await?;
    let all = Request::Check {
        workspace: client.workspace,
        run: None,
    };
    let Response::Kept(kept) = client.call(all).await? else {
        return Err("no kept list".into());
    };
    let [redone] = kept.as_slice() else {
        return Err(format!("{kept:?}").into());
    };
    assert_ne!(redone.run, run);
    let inspect = Request::Inspect { run: redone.run };
    let Response::Report(report) = client.call(inspect).await? else {
        return Err("no report".into());
    };
    assert!(report.kept.is_some_and(|kept| kept.auto));
    Ok(())
}

#[tokio::test]
async fn a_redo_that_fails_is_not_tried_again() -> TestResult {
    let once = |reply: serde_json::Value| json!({ "times": 1, "reply": reply });
    let script = json!([
        { "seen": "No longer true", "reply": { "terminal_error": "the server is gone" } },
        once(call("a", "read_file", json!({ "path": "note.txt" }))),
        once(call(
            "b",
            "progress",
            json!({ "updates": [
            { "id": "r1", "text": "the word", "state": "done",
              "evidence": ["heliotrope"] } ] })
        )),
        once(reply("heliotrope"))
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let client = fixture.start().await?;
    client
        .runtime
        .recheck_pages_every(std::time::Duration::from_secs(6));
    let run = client
        .start("main", "what is the word", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    client.call(Request::Auto { run, on: true }).await?;
    std::fs::write(fixture.temp.path().join("work/note.txt"), "vermilion")?;
    broken(&client, 1).await?;
    let list = || Request::ListRuns {
        workspace: client.workspace,
        limit: 20,
    };
    let runs = || async {
        match client.call(list()).await? {
            Response::Runs(runs) => Ok::<_, Box<dyn std::error::Error>>(runs),
            other => Err(format!("{other:?}").into()),
        }
    };
    let stopped = loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let found = runs().await?;
        let redo = found.iter().find(|one| one.id != run);
        if let Some(redo) = redo.filter(|one| one.waiting.is_some()) {
            break redo.id;
        }
    };
    std::fs::write(fixture.temp.path().join("work/note.txt"), "ochre")?;
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert_eq!(runs().await?.len(), 2);
    client.call(Request::Cancel { run: stopped }).await?;
    let blocked = loop {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let inspect = Request::Inspect { run };
        let Response::Report(report) = client.call(inspect).await? else {
            return Err("no report".into());
        };
        if let Some(why) = report.kept.and_then(|kept| kept.blocked) {
            break why;
        }
    };
    assert!(blocked.contains("did not finish"), "{blocked}");
    assert_eq!(runs().await?.len(), 2);
    Ok(())
}
