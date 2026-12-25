use super::*;

#[test]
fn unconfigured_scripts_get_an_actionable_error() -> TestResult {
    let ren = Ren::new()?;
    let output = ren.run(&["--json", "hello"])?;
    assert_eq!(output.status.code(), Some(2));
    let error: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(error["error"]["kind"], "not_set_up");
    // A data directory the daemon would refuse is reported, not hidden in a log.
    let open = ren.temp.path().join("open");
    fs::create_dir(&open)?;
    fs::set_permissions(&open, std::os::unix::fs::PermissionsExt::from_mode(0o755))?;
    let output = ren.command(&["work"]).env("REN_DATA_DIR", &open).output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8(output.stderr)?.contains("other users"));
    // Interactive-only commands do not hang without a terminal.
    assert_eq!(ren.code(&[])?, Some(2));
    assert_eq!(ren.code(&["new"])?, Some(2));
    Ok(())
}

#[test]
fn asks_a_document_question_and_continues_after_a_restart() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let question = "which database does the design use?";
    let answer = ren.ok(&[question])?;
    assert_eq!(answer, "Ren keeps its state in a SQLite database.\n");

    ren.kill_daemon()?;
    ren.ok(&["run", "main", "thanks"])?;
    ren.kill_daemon()?;
    let history = ren.history()?;
    let roles: Vec<Role> = history.iter().map(|(role, ..)| *role).collect();
    assert_eq!(
        roles,
        [
            Role::User,
            Role::Assistant,
            Role::Assistant,
            Role::User,
            Role::Assistant
        ]
    );
    assert_eq!(history[0].1, question);
    assert!(history[1].2[0].starts_with("read_file"), "{history:?}");
    Ok(())
}

#[test]
fn agents_routing_and_reserved_words() -> TestResult {
    let ren = Ren::new()?;
    // Concurrent first launches must yield one daemon, one workspace and one `main`.
    let script = fixture("mock/read-document.json");
    let setup = [
        "settings",
        "--script",
        &script.to_string_lossy(),
        "--no-verify",
    ];
    let mut racing = Vec::new();
    for _ in 0..4 {
        racing.push(ren.command(&setup).stdout(Stdio::null()).spawn()?);
    }
    for mut child in racing {
        assert!(child.wait()?.success());
    }

    ren.ok(&["new", "sora", "Help", "me", "research."])?;
    assert_eq!(ren.code(&["new", "SORA", "again"])?, Some(2));
    assert_eq!(ren.code(&["new", "main", "x"])?, Some(2));
    assert_eq!(ren.code(&["new", "bad name", "x"])?, Some(2));
    assert_eq!(ren.code(&["new", "mori"])?, Some(2));
    // A typo never creates an agent.
    assert_eq!(ren.code(&["@sroa", "hi"])?, Some(2));
    let team = ren.json(&["team", "--json"])?;
    assert_eq!(team["agents"].as_array().map(Vec::len), Some(2));

    ren.ok(&["@sora", "hello"])?;
    ren.ok(&["--", "memory"])?;
    ren.ok(&["run", "main", "--", "--help"])?;
    for command in [
        &["memory", "bogus"][..],
        &["stop", "x"],
        &["approve", "x"],
        &["--bogus"],
    ] {
        assert_eq!(ren.code(command)?, Some(2), "{command:?}");
    }
    let work = ren.json(&["work", "--json"])?;
    let runs: Vec<(&str, &str)> = work["runs"]
        .as_array()
        .ok_or("no runs")?
        .iter()
        .filter_map(|run| Some((run["agent"].as_str()?, run["input"].as_str()?)))
        .collect();
    assert_eq!(
        runs,
        [("main", "--help"), ("main", "memory"), ("sora", "hello")]
    );
    Ok(())
}

#[test]
fn a_tool_that_does_not_exist_or_has_bad_arguments_changes_nothing() -> TestResult {
    let ren = Ren::new()?;
    let call = |name: &str, arguments: Value| {
        json!({"finish_reason": "tool_calls",
               "tool_calls": [{"id": "c1", "name": name, "arguments": arguments}]})
    };
    let reply = |text: &str| json!({"finish_reason": "stop", "content": text});
    let script = json!([
        {"role": "tool", "reply": {"response": reply("I could not do that.")}},
        {"contains": "write", "reply": {"response":
            call("write_file", json!({"path": "storage.toml", "content": "gone"}))}},
        {"contains": "escape", "reply": {"response":
            call("read_file", json!({"path": "../data/ren.db"}))}},
        {"reply": {"response": call("read_file", json!({"nonsense": 1}))}},
    ]);
    let path = ren.temp.path().join("script.json");
    fs::write(&path, script.to_string())?;
    ren.ok(&[
        "settings",
        "--script",
        &path.to_string_lossy(),
        "--no-verify",
    ])?;
    let before = fs::read(ren.work().join("storage.toml"))?;
    for task in ["write it", "escape the workspace", "read badly"] {
        assert_eq!(ren.ok(&[task])?, "I could not do that.\n", "{task}");
    }
    assert_eq!(fs::read(ren.work().join("storage.toml"))?, before);
    let work = ren.json(&["work", "--json"])?;
    let runs = work["runs"].as_array().ok_or("no runs")?;
    assert!(
        runs.iter().all(|run| run["status"] == "completed"),
        "{work}"
    );
    Ok(())
}

#[test]
fn clients_are_woken_by_changes_instead_of_polling() -> TestResult {
    use protocol::{
        EventCursor, Outcome, PROTOCOL_VERSION, Request, RequestEnvelope, Response,
        decode_response, encode,
    };
    use std::os::unix::net::UnixStream;
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let watch = |after| -> TestResult<UnixStream> {
        let mut stream = UnixStream::connect(ren.data().join("rend.sock"))?;
        stream.write_all(&encode(&RequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "00000000-0000-0000-0000-000000000009".parse()?,
            request: Request::Watch { after },
        })?)?;
        Ok(stream)
    };
    let changed = |stream: UnixStream| -> TestResult<EventCursor> {
        stream.set_read_timeout(Some(DEADLINE))?;
        let mut frame = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut frame)?;
        match decode_response(&frame)?.outcome {
            Outcome::Ok(Response::Changed(cursor)) => Ok(cursor),
            other => Err(format!("{other:?}").into()),
        }
    };
    let latest = changed(watch(EventCursor::START)?)?;
    let waiting = watch(latest)?;
    waiting.set_read_timeout(Some(Duration::from_millis(200)))?;
    assert!(
        (&waiting).read(&mut [0]).is_err(),
        "answered with no change"
    );
    ren.ok(&["hello"])?;
    assert!(changed(waiting)? > latest);
    Ok(())
}

#[test]
fn interrupting_the_client_cancels_the_task() -> TestResult {
    let (endpoint, requests) = fake_model(vec![None])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    let mut client = ren
        .command(&["wait forever"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    requests.recv_timeout(DEADLINE)?;
    Command::new("kill")
        .args(["-INT", &client.id().to_string()])
        .status()?;
    assert_eq!(client.wait()?.code(), Some(130));
    let work = ren.json(&["work", "--json"])?;
    assert_eq!(work["runs"][0]["status"], "cancelled");
    Ok(())
}

#[test]
fn leaving_a_task_that_was_already_running_does_not_stop_it() -> TestResult {
    let (endpoint, requests) = fake_model(vec![None])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    let run = ren.ok(&["run", "main", "--detach", "--", "wait forever"])?;
    requests.recv_timeout(DEADLINE)?;
    let mut watching = ren
        .command(&["continue", run.trim()])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()?;
    thread::sleep(Duration::from_millis(500));
    Command::new("kill")
        .args(["-INT", &watching.id().to_string()])
        .status()?;
    assert_eq!(watching.wait()?.code(), Some(130));
    let work = ren.json(&["work", "--json"])?;
    assert_eq!(work["runs"][0]["status"], "running");
    Ok(())
}

#[test]
fn the_shell_names_the_server_the_agent_really_uses() -> TestResult {
    let (endpoint, _requests) = fake_model(vec![None])?;
    let ren = Ren::new()?;
    use_mock(&ren)?;
    ren.ok(&["new", "sora", "helps"])?;
    let own = [
        "settings",
        "--agent",
        "sora",
        "--model",
        "own-model",
        "--endpoint",
        &endpoint,
        "--no-verify",
    ];
    ren.ok(&own)?;
    let output = ren.run(&["run", "sora", "--detach", "--", "hello"])?;
    let shown = String::from_utf8(output.stderr)?;
    assert!(shown.contains("own-model"), "{shown}");
    let output = ren.run(&["ask", "sora", "--detach", "--", "hello"])?;
    let shown = String::from_utf8(output.stderr)?;
    let header = shown.lines().find(|line| line.starts_with('@'));
    assert!(
        header.is_some_and(|line| line.contains("own-model")),
        "{shown}"
    );
    let output = ren.run(&["run", "main", "--detach", "--", "hello"])?;
    let shown = String::from_utf8(output.stderr)?;
    assert!(!shown.contains("own-model"), "{shown}");
    Ok(())
}

#[test]
fn the_shell_says_when_a_goal_is_not_all_done_or_nothing_was_run() -> TestResult {
    let ren = Ren::new()?;
    let script = ren.temp.path().join("claims.json");
    let say = |text: &str| json!({ "response": { "finish_reason": "stop", "content": text } });
    let blocked = json!({ "updates": [{ "id": "r1", "text": "send the mail", "state": "blocked",
        "note": "no mail tool" }] });
    let rules = json!([
        { "role": "user", "contains": "run the tests", "reply": say("All tests passed.") },
        { "seen": "recorded r1", "reply": say("It could not be sent.") },
        { "role": "user", "contains": "send the mail", "reply": { "response": {
            "finish_reason": "tool_calls",
            "tool_calls": [{ "id": "p1", "name": "progress", "arguments": blocked }] } } },
        { "reply": say("Hello.") }
    ]);
    fs::write(&script, rules.to_string())?;
    let script = script.to_str().ok_or("not text")?;
    ren.ok(&["settings", "--script", script, "--no-verify"])?;
    let told = |arguments: &[&str]| -> TestResult<(Option<i32>, String)> {
        let output = ren.run(arguments)?;
        Ok((output.status.code(), String::from_utf8(output.stderr)?))
    };
    let (code, shown) = told(&["run", "main", "--goal", "--", "send the mail"])?;
    assert_eq!(code, Some(1), "{shown}");
    assert!(shown.contains("not all of the goal was done"), "{shown}");
    let (code, shown) = told(&["run the tests"])?;
    assert_eq!(code, Some(0), "{shown}");
    assert!(shown.contains("nothing was run or changed"), "{shown}");
    let (code, shown) = told(&["good morning"])?;
    assert_eq!(code, Some(0), "{shown}");
    assert!(!shown.contains("nothing was run"), "{shown}");
    assert!(!shown.contains("not all of the goal"), "{shown}");
    Ok(())
}
