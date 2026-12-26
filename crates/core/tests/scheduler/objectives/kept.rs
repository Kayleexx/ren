use super::*;

#[tokio::test]
async fn a_kept_goal_says_which_part_stopped_holding_without_asking_a_model() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the limit is 60 and the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the value of RATE_LIMIT", "state": "done", "evidence": ["60"] },
            { "id": "r2", "text": "the value of BURST_SIZE", "state": "done",
              "evidence": ["pub const BURST_SIZE: u32 = 10;"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.rs");
    let rate = "pub const RATE_LIMIT: u32 = 60;\n";
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::write(&file, format!("{rate}{burst}"))?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    let calls = client
        .finished(run)
        .await?
        .objective
        .ok_or("no objective")?
        .spent
        .calls;

    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);

    std::fs::write(&file, format!("// limits\n{rate}{burst}"))?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);

    std::fs::write(&file, format!("{rate}pub const BURST_SIZE: u32 = 25;\n"))?;
    let view = checked(&client, run).await?;
    assert_eq!(view.holding, Holding::Broken);
    let holding: Vec<(&str, Holding)> = view
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.holding))
        .collect();
    assert_eq!(holding, [("r1", Holding::Holds), ("r2", Holding::Broken)]);
    assert_eq!(view.items[1].changed, ["limits.rs"]);

    std::fs::remove_file(&file)?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Broken);
    let spent = client.inspect(run).await?.objective.ok_or("no objective")?;
    assert_eq!(spent.spent.calls, calls);
    Ok(())
}

#[tokio::test]
async fn a_plain_answer_breaks_when_a_line_it_quotes_is_gone() -> TestResult {
    let line = "pub const TIMEOUT: u32 = 30;";
    for (answer, when_gone) in [
        (
            format!("It is 30 (`limits.rs` says `{line}`)."),
            Holding::Broken,
        ),
        (
            format!("In limits.rs:\n```rust\n{line}\n```"),
            Holding::Broken,
        ),
        (
            "`TIMEOUT` is 30, see `never = there`.".to_owned(),
            Holding::Changed,
        ),
    ] {
        let script = json!([
            { "role": "tool", "reply": reply(&answer) },
            { "role": "user", "reply": calls("read_file", json!({ "path": "limits.rs" })) }
        ]);
        let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
        let file = fixture.temp.path().join("work/limits.rs");
        std::fs::write(&file, format!("{line}\n"))?;
        let client = fixture.start().await?;
        let run = client.submit("main", "what is the timeout").await?;
        client.finished(run).await?;
        client.call(Request::Keep { run, on: true }).await?;
        assert_eq!(checked(&client, run).await?.holding, Holding::Holds);
        std::fs::write(&file, "pub const TIMEOUT: u32 = 300;\n")?;
        let view = checked(&client, run).await?;
        assert_eq!(view.holding, when_gone, "{answer}");
        let quote = view.items[0].quote.as_deref();
        assert_eq!(quote, (when_gone == Holding::Broken).then_some(line));
        client.runtime.shutdown().await;
    }
    Ok(())
}

#[tokio::test]
async fn json_answers_attached_files_and_follow_ups_are_compared_too() -> TestResult {
    let script = json!([
        { "role": "user", "contains": "hello", "reply": reply("hi, `max_users = 9`") },
        { "role": "user", "contains": "as json",
          "reply": reply(r#"{"max_users":250,"name":"acme"}"#) },
        { "role": "user", "contains": "again", "reply": reply("As said, `max_users = 250`.") },
        { "role": "user", "reply": reply("The limit is `max_users = 250`.") }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.toml");
    let was = "[plan]\nname = \"acme\"\nmax_users = 250\n";
    std::fs::write(&file, was)?;
    let client = fixture.start().await?;
    let mut runs = Vec::new();
    for asked in [
        "what is the limit in @limits.toml",
        "say it again",
        "the limit in @limits.toml as json",
        "hello",
    ] {
        let run = client.submit("main", asked).await?;
        client.finished(run).await?;
        client.call(Request::Keep { run, on: true }).await?;
        runs.push((run, asked));
    }
    let (unread, _) = runs.pop().ok_or("no runs")?;
    let view = checked(&client, unread).await?;
    assert_eq!(view.holding, Holding::Unproven, "{view:?}");
    for (run, asked) in &runs {
        let view = checked(&client, *run).await?;
        assert_eq!(view.holding, Holding::Holds, "{asked}: {view:?}");
    }
    std::fs::write(&file, was.replace("250", "500"))?;
    for (run, asked) in &runs {
        let view = checked(&client, *run).await?;
        assert_eq!(view.holding, Holding::Broken, "{asked}: {view:?}");
    }
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_goal_that_did_nothing_is_not_called_finished_or_true() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("It says \"the queue holds 40 jobs\". I could not send it.") },
        { "seen": "the queue holds", "reply": call("p1", "progress", json!({ "updates": [
            { "id": "r1", "text": "send the mail", "state": "blocked", "note": "no mail tool" } ] })) },
        { "reply": call("r0", "read_file", json!({ "path": "queue.md" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let queue = fixture.temp.path().join("work/queue.md");
    std::fs::write(queue, "the queue holds 40 jobs\n")?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "send the mail", Some(budget(8)))
        .await?;
    let report = client.finished(run).await?;
    assert!(report.run.unmet, "{:?}", report.run);
    client.call(Request::Keep { run, on: true }).await?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Unproven);

    let more = "@a.md @b.md @c.md @d.md @e.md @f.md";
    for name in ["a", "b", "c", "d", "e", "f"] {
        let file = fixture.temp.path().join(format!("work/{name}.md"));
        std::fs::write(file, "text\n")?;
    }
    let refused = client.submit("main", more).await;
    let refused = refused.err().ok_or("the sixth file was dropped")?;
    assert!(refused.to_string().contains("@f.md"), "{refused}");
    client.runtime.shutdown().await;
    Ok(())
}

#[tokio::test]
async fn a_sentence_quoted_in_the_note_is_what_gets_rechecked() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the burst size", "state": "done", "evidence": ["p1"],
              "note": "it says \"pub const BURST_SIZE: u32 = 10;\" and \"never on the page\"" } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let file = fixture.temp.path().join("work/limits.rs");
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::write(&file, burst)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    client.finished(run).await?;

    std::fs::write(&file, format!("// an advert\n{burst}"))?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Holds);
    std::fs::write(&file, "pub const BURST_SIZE: u32 = 25;\n")?;
    assert_eq!(checked(&client, run).await?.holding, Holding::Broken);
    Ok(())
}

#[tokio::test]
async fn a_quote_sent_line_by_line_counts_only_when_the_lines_are_together() -> TestResult {
    let script = json!([
        { "seen": "not usable as evidence: invented", "reply": reply("noted") },
        { "seen": "recorded r2", "reply": call("p3", "progress", json!({ "updates": [
            { "id": "r3", "text": "three", "state": "done",
              "evidence": ["pub enum Rejected {", "invented"] } ] })) },
        { "seen": "TooLarge,", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "one", "state": "done",
              "evidence": ["pub enum Rejected {", "    Empty,", "    TooLarge,", "}"] },
            { "id": "r2", "text": "two", "state": "done",
              "evidence": ["Rejected {\\n    Empty,\\n    TooLarge,\\n}"] },
            { "id": "r4", "text": "four", "state": "done",
              "evidence": ["pub enum Rejected {", "    Empty,", "    TooLarge,"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "upload.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    std::fs::write(
        fixture.temp.path().join("work/upload.rs"),
        "pub enum Rejected {\n    Empty,\n    TooLarge,\n}\n",
    )?;
    let client = fixture.start().await?;
    let run = client.start("main", "name them", Some(budget(4))).await?;
    let report = client.finished(run).await?;
    let objective = report.objective.ok_or("no objective")?;
    for id in ["r1", "r2", "r4"] {
        assert_eq!(requirement(&objective, id)?.state, RequirementState::Done);
    }
    assert!(requirement(&objective, "r3").is_err(), "{objective:?}");
    Ok(())
}

#[tokio::test]
async fn a_kept_result_notices_by_itself_when_a_cited_file_changes() -> TestResult {
    let script = json!([
        { "seen": "recorded r1", "reply": reply("the burst is 10") },
        { "seen": "BURST", "reply": call("p2", "progress", json!({ "updates": [
            { "id": "r1", "text": "the value of BURST_SIZE", "state": "done",
              "evidence": ["pub const BURST_SIZE: u32 = 10;"] } ] })) },
        { "reply": call("p1", "read_file", json!({ "path": "src/limits.rs" })) }
    ]);
    let fixture = Fixture::new(Machine::with(4, 8 * GIB), script)?;
    let folder = fixture.temp.path().join("work/src");
    let file = folder.join("limits.rs");
    let burst = "pub const BURST_SIZE: u32 = 10;\n";
    std::fs::create_dir_all(&folder)?;
    std::fs::write(&file, burst)?;
    let client = fixture.start().await?;
    let run = client
        .start("main", "read the limits", Some(budget(8)))
        .await?;
    client.finished(run).await?;
    broken(&client, 0).await?;

    std::fs::write(folder.join("next"), "pub const BURST_SIZE: u32 = 25;\n")?;
    std::fs::rename(folder.join("next"), &file)?;
    let found = broken(&client, 1).await?;
    assert_eq!((found[0].run, found[0].broken, found[0].total), (run, 1, 1));

    std::fs::write(&file, burst)?;
    broken(&client, 0).await?;

    std::fs::remove_dir_all(&folder)?;
    broken(&client, 1).await?;
    std::fs::create_dir_all(&folder)?;
    std::fs::write(&file, burst)?;
    broken(&client, 0).await?;

    client.runtime.shutdown().await;
    drop(client);
    std::fs::write(&file, "gone\n")?;
    let client = fixture.start().await?;
    broken(&client, 1).await?;
    Ok(())
}
