use super::*;

#[test]
fn delegation_returns_to_the_asking_conversation_in_both_directions() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    ren.ok(&["new", "sora", "Research."])?;
    let question = "which database does the design use?";
    let answer = "Ren keeps its state in a SQLite database.";
    let from_sora = ren.ok(&["ask", "@main", question, "--from", "@sora"])?;
    assert!(from_sora.contains(answer), "{from_sora}");
    let from_main = ren.ok(&["ask", "sora", question])?;
    assert!(from_main.contains(answer), "{from_main}");
    assert_eq!(ren.code(&["ask", "main", "x"])?, Some(2));
    assert_eq!(ren.code(&["ask", "nobody", "x"])?, Some(2));

    let work = ren.json(&["work", "--json"])?;
    let runs = work["runs"].as_array().ok_or("no runs")?;
    assert_eq!(runs.len(), 4, "{work}");
    assert!(
        runs.iter().all(|run| run["status"] == "completed"),
        "{work}"
    );

    ren.kill_daemon()?;
    for (asker, helper) in [("sora", "main"), ("main", "sora")] {
        let history = ren.history_of(asker)?;
        let said: Vec<&str> = history.iter().map(|(_, text, _)| text.as_str()).collect();
        assert_eq!(said.len(), 2, "@{asker}: {said:?}");
        assert_eq!(said[0], format!("ask @{helper}: {question}"));
        assert!(
            said[1].starts_with(&format!("@{helper} reported:")) && said[1].contains(answer),
            "@{asker}: {said:?}"
        );
    }
    Ok(())
}

#[test]
fn detached_work_is_blocked_answered_resumed_and_stopped_from_the_command_line() -> TestResult {
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "user", "contains": "split", "reply": { "response": {
                "finish_reason": "tool_calls", "tool_calls": [{ "id": "c1", "name": "delegate",
                    "arguments": { "agent": "sora", "task": "the part" } }] } } },
            { "role": "user", "contains": "the part",
              "reply": { "response": { "content": "42", "finish_reason": "stop" } } },
            { "role": "tool", "reply": { "response": {
                "content": "total is 42", "finish_reason": "stop" } } },
            { "delay_ms": 60000, "reply": { "response": {
                "content": "never", "finish_reason": "stop" } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    ren.ok(&["new", "sora", "helps"])?;

    // A script is never asked a hidden question: it gets the blocked status and the id.
    let blocked = ren.run(&["--json", "run", "main", "split this"])?;
    assert_eq!(blocked.status.code(), Some(3));
    let questions: Value = serde_json::from_slice(&blocked.stdout)?;
    let question = questions["blocked"][0]["operation"]
        .as_str()
        .ok_or("no question")?;
    assert_eq!(questions["blocked"][0]["tool"], "delegate");
    let run = questions["blocked"][0]["run"].as_str().ok_or("no run")?;
    assert!(ren.ok(&["inspect", run])?.contains("ren approve"));
    ren.ok(&["approve", question])?;
    assert_eq!(ren.code(&["deny", question])?, Some(2), "answered twice");
    assert!(ren.ok(&["continue", run])?.contains("total is 42"));
    assert!(ren.ok(&["inspect", run])?.contains("delegated"));

    // Killed right after completion: the result stays, once, and nothing runs again.
    let completed = ren.ok(&["--json", "inspect", run])?;
    ren.kill_daemon()?;
    assert_eq!(ren.ok(&["--json", "inspect", run])?, completed);

    let detached = ren.ok(&["run", "main", "take forever", "--detach"])?;
    let detached = detached.trim();
    assert!(ren.ok(&["work"])?.contains(detached));
    assert!(ren.ok(&["stop", detached])?.contains("cancelled"));

    ren.ok(&["permissions", "main", "read_file", "deny"])?;
    assert!(
        ren.ok(&["permissions", "main"])?
            .contains("read_file      deny")
    );
    assert_eq!(ren.code(&["permissions", "main", "rm", "allow"])?, Some(2));
    Ok(())
}

#[test]
fn a_local_model_gets_one_request_at_a_time_however_many_agents_ask() -> TestResult {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let busy = Arc::new(AtomicUsize::new(0));
    let most = Arc::new(AtomicUsize::new(0));
    let (seen_busy, seen_most) = (Arc::clone(&busy), Arc::clone(&most));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (busy, most) = (Arc::clone(&seen_busy), Arc::clone(&seen_most));
            thread::spawn(move || {
                let Ok((_, mut stream)) = read_request(stream) else {
                    return;
                };
                most.fetch_max(busy.fetch_add(1, SeqCst) + 1, SeqCst);
                thread::sleep(Duration::from_millis(150));
                busy.fetch_sub(1, SeqCst);
                let chunk =
                    json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}]});
                let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                     Content-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                    sse.len()
                );
            });
        }
    });
    let ren = Ren::new()?;
    ren.ok(&[
        "settings",
        "--model",
        "fake",
        "--endpoint",
        &endpoint,
        "--context-tokens",
        "8192",
        "--no-verify",
    ])?;
    let mut runs = Vec::new();
    for name in ["a", "b", "c", "d"] {
        ren.ok(&["new", name, "works"])?;
        runs.push(ren.ok(&["run", name, "--detach", "go"])?);
    }
    for run in runs {
        assert!(ren.ok(&["continue", run.trim()])?.contains("ok"));
    }
    assert_eq!(most.load(SeqCst), 1);
    Ok(())
}

#[test]
fn an_objective_is_started_inspected_and_a_failed_task_continued_from_the_command_line()
-> TestResult {
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    let reply =
        |content: &str| json!({ "response": { "content": content, "finish_reason": "stop" } });
    let call = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    fs::write(
        &script,
        json!([
            { "contains": "did not pass",
              "reply": call("p3", "progress", json!({ "id": "r1", "state": "done", "evidence": ["c2"],
                  "check": { "path": "storage.toml", "contains": "SQLite" } })) },
            { "contains": "[done, evidenced", "reply": reply("SQLite, read from storage.toml") },
            { "contains": "r1 [pending]", "seen": "SQLite",
              "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["c2"],
                  "check": { "path": "storage.toml", "contains": "sqlite" } })) },
            { "contains": "r1 [pending]", "reply": call("c2", "read_file", json!({ "path": "storage.toml" })) },
            { "contains": "No requirements recorded",
              "reply": call("p1", "progress", json!({ "id": "r1", "text": "name the database", "state": "pending" })) },
            { "contains": "original request: broken one", "reply": reply("picked up the first") },
            { "contains": "broken", "reply": { "terminal_error": "the model gave up" } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    let answer = ren.ok(&[
        "run",
        "main",
        "--goal",
        "--budget",
        "quick",
        "--",
        "which database?",
    ])?;
    assert!(
        answer.contains("SQLite, read from storage.toml"),
        "{answer}"
    );
    let work = ren.json(&["work", "--json"])?;
    let id = work["runs"][0]["id"].as_str().ok_or("no id")?.to_owned();
    let shown = ren.json(&["goal", &id, "show", "--json"])?;
    let requirement = &shown["goal"]["requirements"][0];
    assert_eq!(requirement["state"], "done", "{shown}");
    assert_eq!(requirement["support"], "found", "{shown}");
    for command in [vec!["goal", &id, "show"], vec!["inspect", &id]] {
        let said = ren.ok(&command)?;
        assert!(
            said.contains(" tokens") && said.contains("step"),
            "{command:?}: {said}"
        );
        assert!(
            !said.contains(" words") && !said.contains("model calls"),
            "{command:?}: {said}"
        );
    }
    assert_eq!(ren.code(&["goal", &id, "pause"])?, Some(2));

    assert_ne!(ren.code(&["run", "main", "--", "broken one"])?, Some(0));
    assert_ne!(ren.code(&["run", "main", "--", "broken two"])?, Some(0));
    let work = ren.json(&["work", "--json"])?;
    let failed = work["runs"]
        .as_array()
        .ok_or("runs")?
        .iter()
        .find(|run| run["status"] == "failed" && run["input"] == "broken one")
        .ok_or("no failed run")?;
    let failed = failed["id"].as_str().ok_or("no id")?.to_owned();
    let again = ren.ok(&["continue", &failed])?;
    assert!(again.contains("picked up the first"), "{again}");
    let shown = ren.ok(&["continue", &id])?;
    assert!(shown.contains("SQLite, read from storage.toml"), "{shown}");
    Ok(())
}

#[test]
fn a_failure_is_not_printed_twice() -> TestResult {
    let ren = Ren::new()?;
    let script = ren.work().join("broken.json");
    fs::write(
        &script,
        r#"[{"times":3,"reply":{"interrupted":"the reply broke off"}},
            {"reply":{"terminal_error":"the key was refused"}}]"#,
    )?;
    ren.ok(&[
        "settings",
        "--script",
        &script.to_string_lossy(),
        "--no-verify",
    ])?;
    let output = ren.run(&["hello"])?;
    let said = String::from_utf8(output.stderr)?;
    assert_eq!(output.status.code(), Some(1), "{said}");
    assert_eq!(said.matches("(discarded:").count(), 1, "{said}");
    assert_eq!(said.matches("failed:").count(), 1, "{said}");
    Ok(())
}

#[test]
fn the_first_command_says_a_background_program_was_started() -> TestResult {
    let ren = Ren::new()?;
    let said = |arguments: &[&str]| -> TestResult<String> {
        Ok(String::from_utf8(ren.run(arguments)?.stderr)?)
    };
    let first = said(&["work"])?;
    assert!(first.contains("rend"), "{first}");
    assert!(first.contains("`ren shutdown` stops it"), "{first}");
    ren.ok(&["shutdown"])?;
    let again = said(&["work"])?;
    assert!(!again.contains("rend"), "{again}");
    Ok(())
}

#[test]
fn a_copy_of_the_project_is_never_answered_from_the_original() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let copy = ren.temp.path().join("copy");
    fs::create_dir(&copy)?;
    fs::write(copy.join("storage.toml"), "database = \"Other\"\n")?;
    let inside = ren.work().join("tree");
    fs::create_dir(&inside)?;
    fs::create_dir(ren.work().join(".git"))?;
    fs::write(inside.join(".git"), "gitdir: /x/.git/worktrees/tree\n")?;
    for folder in [&copy, &inside] {
        for arguments in [&["team"][..], &["which database is used?"], &["settings"]] {
            let output = ren.command(arguments).current_dir(folder).output()?;
            let told = String::from_utf8(output.stderr)?;
            assert_eq!(output.status.code(), Some(2), "{arguments:?} {told}");
            assert!(told.contains(&*folder.to_string_lossy()), "{told}");
        }
    }
    Ok(())
}

#[test]
fn a_strict_check_fails_when_ren_cannot_tell() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    assert_eq!(ren.code(&["check"])?, Some(0));
    assert_eq!(
        ren.code(&["check", "--strict"])?,
        Some(1),
        "nothing is kept"
    );
    let task = ren.json(&["which database is used?", "--json"])?;
    let run = task["report"]["run"]["id"]
        .as_str()
        .or(task["run"]["id"].as_str())
        .ok_or_else(|| format!("no id in {task}"))?
        .to_owned();
    assert_eq!(ren.code(&["check", &run])?, Some(2), "it is not kept");
    ren.ok(&["check", &run, "--keep"])?;
    let strict = ren.run(&["check", "--strict"])?;
    assert_eq!(strict.status.code(), Some(0), "{strict:?}");
    fs::write(ren.work().join("storage.toml"), "engine = \"other\"\n")?;
    let checked = ren.run(&["check", &run])?;
    let shown = String::from_utf8(checked.stdout)?;
    assert!(shown.contains("can't verify"), "{shown}");
    assert_eq!(checked.status.code(), Some(0));
    assert_eq!(ren.code(&["check", "--strict"])?, Some(1));
    Ok(())
}

#[test]
fn a_change_written_without_review_says_it_was_not_checked() -> TestResult {
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool",
              "reply": { "response": { "content": "it works", "finish_reason": "stop" } } },
            { "role": "user", "reply": { "response": { "finish_reason": "tool_calls",
                "tool_calls": [{ "id": "c1", "name": "create_file",
                    "arguments": { "path": "made.txt", "content": "hi\n" } }] } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    ren.ok(&["settings", "--script", script, "--no-verify"])?;
    ren.ok(&["permissions", "main", "edit_files", "allow"])?;
    ren.ok(&["run", "main", "make it"])?;
    let work = ren.json(&["work", "--json"])?;
    let run = work["runs"][0]["id"].as_str().ok_or("no run")?;
    let told = ren.ok(&["inspect", run])?;
    assert!(
        told.contains("Not checked: no test was run on it"),
        "{told}"
    );
    Ok(())
}
