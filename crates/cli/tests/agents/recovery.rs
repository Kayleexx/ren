use super::*;
use std::os::unix::fs::PermissionsExt as _;

#[test]
fn a_killed_daemon_resumes_without_repeating_recorded_steps() -> TestResult {
    let call = json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
        "function": {"name": "read_file", "arguments": "{\"path\":\"note.toml\"}"}}]});
    let (endpoint, requests) = fake_model(vec![
        Some(call.clone()),
        None,
        Some(json!({"content": "from the old file"})),
        Some(json!({"content": "all done"})),
    ])?;
    let ren = Ren::new()?;
    fs::write(ren.work().join("note.toml"), "value = \"original\"")?;
    use_endpoint(&ren, &endpoint)?;

    let mut client = ren
        .command(&["read the note"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let first = requests.recv_timeout(DEADLINE)?;
    let second = requests.recv_timeout(DEADLINE)?;
    // The model call and the tool result are recorded; the next answer is in flight.
    ren.kill_daemon()?;
    client.wait()?;
    // A repeated tool call would now read different content.
    fs::write(ren.work().join("note.toml"), "value = \"changed\"")?;
    ren.ok(&["work"])?;

    let third = requests.recv_timeout(DEADLINE)?;
    assert_eq!(first["messages"].as_array().map(Vec::len), Some(2));
    assert_eq!(third["messages"], second["messages"]);
    assert!(third.to_string().contains("original"));
    let fourth = requests.recv_timeout(DEADLINE)?;
    let kept = fourth["messages"].as_array().ok_or("no messages")?;
    let before = third["messages"].as_array().ok_or("no messages")?;
    assert_eq!(kept.len(), 4);
    assert_eq!(
        kept[..3],
        before[..3],
        "the unchanged prefix is sent as it was"
    );
    assert!(kept[3].to_string().contains("changed"));
    let deadline = Instant::now() + DEADLINE;
    loop {
        let work = ren.json(&["work", "--json"])?;
        let runs = work["runs"].as_array().ok_or("no runs")?;
        assert_eq!(runs.len(), 1);
        if runs[0]["status"] == "completed" {
            break;
        }
        assert!(Instant::now() < deadline, "{work}");
        thread::sleep(Duration::from_millis(20));
    }
    ren.kill_daemon()?;
    // One question, one tool turn, one accepted answer.
    let history = ren.history()?;
    assert_eq!(history.len(), 3);
    assert_eq!(history[2].1, "all done");
    Ok(())
}

#[test]
fn simultaneous_writers_and_a_killed_daemon_lose_no_acknowledged_note() -> TestResult {
    let ren = Ren::new()?;
    use_mock(&ren)?;
    let add = |text: &str| {
        let mut command = ren.command(&[
            "memory", "add", "--shared", "--topic", "deploy", "--topic", "db",
        ]);
        command.arg(text);
        command
    };
    assert!(add("contested").output()?.status.success());
    let found = ren.json(&["memory", "search", "contested", "--json"])?;
    let id = found["memories"][0]["id"].as_str().ok_or("no id")?;
    let short = id[id.len() - 8..].to_owned();

    let (done, acknowledged) = mpsc::channel();
    let mut writers = Vec::new();
    for number in 0..48 {
        let text = format!("note{number:02}");
        let mut command = if number % 4 == 0 {
            ren.command(&["memory", "correct", &short, &text])
        } else {
            add(&text)
        };
        let done = done.clone();
        writers.push(thread::spawn(move || {
            if command.output().is_ok_and(|o| o.status.success()) {
                let _ = done.send(text);
            }
        }));
    }
    drop(done);
    let mut kept = Vec::new();
    for _ in 0..12 {
        kept.push(acknowledged.recv_timeout(DEADLINE)?);
    }
    ren.kill_daemon()?;
    kept.extend(acknowledged.iter());
    for writer in writers {
        writer.join().map_err(|_| "writer panicked")?;
    }
    ren.ok(&["memory"])?;

    let db = rusqlite::Connection::open(ren.data().join("ren.db"))?;
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, i64>(0));
    sound(&ren, "after repeated kills")?;
    for text in &kept {
        let sql = format!("SELECT count(*) FROM memory_revisions WHERE content = '{text}'");
        assert_eq!(count(&sql)?, 1, "{text}");
    }
    let torn = "SELECT count(*) FROM memories m WHERE m.revision !=
        (SELECT count(*) FROM memory_revisions r WHERE r.memory_id = m.id)
        OR m.revision != (SELECT max(revision) FROM memory_revisions r WHERE r.memory_id = m.id)
        OR NOT EXISTS (SELECT 1 FROM evidence e WHERE e.memory_id = m.id)";
    assert_eq!(count(torn)?, 0);
    let written = count("SELECT count(*) FROM memory_revisions")?;
    for key in ["scope:%", "topic:%:deploy", "topic:%:db"] {
        let sql = format!("SELECT revision FROM revisions WHERE key LIKE '{key}'");
        assert_eq!(count(&sql)?, written, "{key}");
    }
    Ok(())
}

#[test]
fn repeated_kills_lose_nothing_and_accept_each_result_once() -> TestResult {
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    let reply =
        |content: &str| json!({ "response": { "content": content, "finish_reason": "stop" } });
    fs::write(
        &script,
        json!([
            { "role": "user", "contains": "split", "delay_ms": 40, "reply": { "response": {
                "finish_reason": "tool_calls", "tool_calls": [{ "id": "c1", "name": "delegate",
                    "arguments": { "agent": "helper", "task": "the part" } }] } } },
            { "role": "user", "delay_ms": 120, "reply": reply("did it") },
            { "role": "tool", "delay_ms": 40, "reply": reply("combined") }
        ])
        .to_string(),
    )?;
    ren.ok(&[
        "settings",
        "--script",
        &script.to_string_lossy(),
        "--no-verify",
    ])?;
    let agents = ["main", "a", "b", "c"];
    for name in ["a", "b", "c", "helper"] {
        ren.ok(&["new", name, "works"])?;
    }
    let mut runs = Vec::new();
    for name in agents {
        ren.ok(&["permissions", name, "delegate", "allow"])?;
        for task in ["split it", "plain one", "plain two"] {
            let run = ren.ok(&["run", name, "--detach", task])?;
            runs.push((task, run.trim().to_owned()));
        }
    }
    // Fewer kills than the limit of interrupted attempts, at different points.
    for pause in [0, 90, 40, 150] {
        thread::sleep(Duration::from_millis(pause));
        let seen = Instant::now() + DEADLINE;
        while !ren.ok(&["work"])?.lines().any(|l| l.starts_with("running")) {
            assert!(Instant::now() < seen, "nothing ran");
        }
        ren.kill_daemon()?;
        ren.ok(&["work"])?;
    }
    let deadline = Instant::now() + DEADLINE;
    let mut recoveries = 0;
    for (task, run) in &runs {
        let report = loop {
            let report = ren.json(&["--json", "inspect", run])?["report"].clone();
            let status = report["run"]["status"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            if status == "completed" {
                break report;
            }
            assert!(status != "failed" && status != "cancelled", "{report}");
            assert!(Instant::now() < deadline, "stuck: {report}");
            thread::sleep(Duration::from_millis(30));
        };
        let children = report["children"].as_array().cloned().unwrap_or_default();
        assert_eq!(
            children.len(),
            usize::from(task.starts_with("split")),
            "{report}"
        );
        for child in &children {
            // Lists leave results out; the helper's own report has it.
            let id = child["id"].as_str().ok_or("child id")?;
            let helper = ren.json(&["--json", "inspect", id])?;
            assert_eq!(helper["report"]["run"]["result"], "did it", "{helper}");
            recoveries += helper["report"]["recoveries"].as_u64().unwrap_or(0);
        }
        recoveries += report["recoveries"].as_u64().unwrap_or(0);
    }
    assert!(recoveries > 0, "no kill landed on running work");
    ren.kill_daemon()?;
    // Each task has exactly one question and one final answer in its conversation.
    for name in agents {
        let history = ren.history_of(name)?;
        let asked = history
            .iter()
            .filter(|(role, ..)| *role == Role::User)
            .count();
        let answered = history
            .iter()
            .filter(|(role, content, _)| *role == Role::Assistant && !content.is_empty())
            .count();
        assert_eq!((asked, answered), (3, 3), "@{name}: {history:?}");
    }
    Ok(())
}

#[test]
fn shutdown_pauses_unfinished_work_and_it_resumes() -> TestResult {
    let (endpoint, requests) = fake_model(vec![None, Some(json!({"content": "resumed"}))])?;
    let ren = Ren::new()?;
    // Stopping nothing neither fails nor starts a daemon.
    assert_eq!(
        ren.ok(&["shutdown"])?,
        "Ren is not running in the background\n"
    );
    assert!(ren.pid()?.is_none());
    use_endpoint(&ren, &endpoint)?;
    let mut client = ren
        .command(&["finish later"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    requests.recv_timeout(DEADLINE)?;
    assert!(ren.ok(&["shutdown"])?.contains("1 unfinished"));
    assert!(ren.pid()?.is_none());
    client.wait()?;

    ren.ok(&["work"])?;
    requests.recv_timeout(DEADLINE)?;
    let deadline = Instant::now() + DEADLINE;
    while ren.json(&["work", "--json"])?["runs"][0]["status"] != "completed" {
        assert!(Instant::now() < deadline, "did not resume");
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

#[test]
fn a_killed_daemon_resumes_an_objective_and_its_helper_without_repeating_finished_work()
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
            { "contains": "[done, evidenced", "reply": reply("SQLite, says sora") },
            { "contains": "Helpers still working", "reply": reply("waiting") },
            { "contains": "r1 [pending]", "seen": "Report from @sora",
              "reply": call("p2", "progress", json!({ "id": "r1", "state": "done", "evidence": ["d1"] })) },
            { "contains": "r1 [pending]",
              "reply": call("d1", "delegate", json!({ "agent": "sora", "task": "name the database in storage.toml" })) },
            { "contains": "No requirements recorded",
              "reply": call("p1", "progress", json!({ "id": "r1", "text": "name the database", "state": "pending" })) },
            { "role": "user", "contains": "name the database in", "reply": call("c1", "read_file", json!({ "path": "storage.toml" })) },
            { "role": "tool", "delay_ms": 1500, "reply": reply("SQLite") }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    ren.ok(&["new", "sora", "helps"])?;
    ren.ok(&["permissions", "main", "delegate", "allow"])?;
    let id = ren
        .ok(&["run", "main", "--goal", "--detach", "--", "which database?"])?
        .trim()
        .to_owned();
    let deadline = Instant::now() + DEADLINE;
    loop {
        let shown = ren.json(&["inspect", &id, "--json"])?;
        let read = shown["report"]["children"]
            .as_array()
            .is_some_and(|c| !c.is_empty())
            && ren.json(&["work", "--json"])?.to_string().contains("sora");
        if read {
            break;
        }
        assert!(Instant::now() < deadline, "{shown}");
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(400));
    ren.kill_daemon()?;
    let answer = ren.ok(&["continue", &id])?;
    assert!(answer.contains("SQLite, says sora"), "{answer}");
    let shown = ren.json(&["goal", &id, "show", "--json"])?;
    assert_eq!(
        shown["goal"]["helpers"].as_array().map(Vec::len),
        Some(1),
        "{shown}"
    );
    assert_eq!(
        shown["goal"]["requirements"][0]["support"], "current",
        "{shown}"
    );
    Ok(())
}

#[test]
fn a_file_change_cut_off_by_a_crash_is_finished_or_never_half_done() -> TestResult {
    let step = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    for moment in ["filled", "swapped", "cleared"] {
        let ren = Ren::new()?;
        let script = ren.temp.path().join("script.json");
        let edit = json!({ "path": "note.txt", "old": "one", "new": "two" });
        fs::write(
            &script,
            json!([
                { "role": "tool", "contains": "changed note.txt", "reply":
                    { "response": { "content": "done", "finish_reason": "stop" } } },
                { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", edit) },
                { "role": "user", "reply": step("r1", "read_file", json!({ "path": "note.txt" })) }
            ])
            .to_string(),
        )?;
        fs::write(ren.work().join("note.txt"), "one\nstays\n")?;
        let script = script.to_str().ok_or("path")?.to_owned();
        ren.ok(&["settings", "--script", &script, "--no-verify"])?;
        let allowed = ren.ok(&["permissions", "main", "edit_files", "allow"])?;
        assert!(allowed.contains("without review"), "{allowed}");
        ren.ok(&["shutdown"])?;
        let crashing = ren
            .command(&["run", "main", "--detach", "change it"])
            .env("REN_CRASH_EDIT", moment)
            .output()?;
        let said = String::from_utf8_lossy(&crashing.stderr);
        assert!(said.contains("without review"), "{said}");
        let run = String::from_utf8(crashing.stdout)?.trim().to_owned();
        let deadline = Instant::now() + DEADLINE;
        while ren.pid()?.is_some() {
            assert!(Instant::now() < deadline, "{moment}: it never crashed");
            thread::sleep(Duration::from_millis(20));
        }
        let now = fs::read_to_string(ren.work().join("note.txt"))?;
        let whole = if moment == "filled" { "one" } else { "two" };
        assert_eq!(now, format!("{whole}\nstays\n"), "{moment}");

        let report = loop {
            let report = ren.json(&["--json", "inspect", &run])?["report"].clone();
            if report["run"]["status"] != "running" {
                break report;
            }
            assert!(Instant::now() < deadline, "{moment}: {report}");
            thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(report["run"]["status"], "completed", "{moment}: {report}");
        assert_eq!(report["edits"].as_array().map(Vec::len), Some(1));
        let now = fs::read_to_string(ren.work().join("note.txt"))?;
        assert_eq!(now, "two\nstays\n", "{moment}");
        let spare = fs::read_dir(ren.work())?
            .filter_map(Result::ok)
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".ren-"));
        assert!(!spare, "{moment}: a spare file was left behind");
    }
    Ok(())
}

#[test]
fn an_apply_cut_off_by_a_crash_finishes_every_file() -> TestResult {
    let step = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    for moment in ["filled", "swapped", "cleared"] {
        let ren = Ren::new()?;
        let script = ren.temp.path().join("script.json");
        let edit = json!({ "path": "note.txt", "old": "one", "new": "two" });
        let make = json!({ "path": "other.txt", "content": "new\n" });
        fs::write(
            &script,
            json!([
                { "role": "tool", "contains": "created other.txt", "reply":
                    { "response": { "content": "done", "finish_reason": "stop" } } },
                { "role": "tool", "contains": "changed note.txt", "reply": step("e2", "create_file", make) },
                { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", edit) },
                { "role": "user", "reply": step("r1", "read_file", json!({ "path": "note.txt" })) }
            ])
            .to_string(),
        )?;
        fs::write(ren.work().join("note.txt"), "one\nstays\n")?;
        let script = script.to_str().ok_or("path")?.to_owned();
        ren.ok(&["settings", "--script", &script, "--no-verify"])?;
        let finished = ren.json(&["--json", "run", "main", "change it"])?;
        let run = finished["run"]["id"].as_str().ok_or("no task")?.to_owned();
        assert_eq!(finished["run"]["draft"], "open", "{finished}");
        assert!(!ren.work().join("other.txt").exists());
        let told = ren.command(&["inspect", &run]).output()?.stdout;
        let told = String::from_utf8(told)?;
        assert!(told.contains("not in your files yet"), "{told}");
        ren.ok(&["shutdown"])?;
        let cut = ren
            .command(&["apply", &run])
            .env("REN_CRASH_EDIT", moment)
            .output()?;
        assert!(!cut.status.success(), "{moment}: it never crashed");
        ren.kill_daemon()?;

        let report = ren.json(&["--json", "inspect", &run])?["report"].clone();
        assert_eq!(report["run"]["draft"], "applied", "{moment}: {report}");
        let now = fs::read_to_string(ren.work().join("note.txt"))?;
        assert_eq!(now, "two\nstays\n", "{moment}");
        let made = fs::read_to_string(ren.work().join("other.txt"))?;
        assert_eq!(made, "new\n", "{moment}");
        let spare = || -> std::io::Result<bool> {
            let mut names = fs::read_dir(ren.work())?.filter_map(Result::ok);
            Ok(names.any(|entry| entry.file_name().to_string_lossy().starts_with(".ren-")))
        };
        assert!(!spare()?, "{moment}: a spare file was left behind");
        sound(&ren, moment)?;

        ren.ok(&["shutdown"])?;
        let started = ren
            .command(&["memory"])
            .env("REN_CRASH_EDIT", moment)
            .output()?;
        assert!(started.status.success(), "{moment}");
        assert!(undo(&ren, &run)?.is_empty(), "{moment}: undo never crashed");
        ren.kill_daemon()?;
        ren.ok(&["memory"])?;
        let reply = String::from_utf8_lossy(&undo(&ren, &run)?).into_owned();
        assert!(
            reply.contains("has no file changes to undo"),
            "{moment}: {reply}"
        );
        let now = fs::read_to_string(ren.work().join("note.txt"))?;
        assert_eq!(now, "one\nstays\n", "{moment}");
        assert!(!ren.work().join("other.txt").exists(), "{moment}");
        assert!(!spare()?, "{moment}: undo left a spare file behind");
        sound(&ren, moment)?;
    }
    Ok(())
}

fn changed() -> TestResult<(Ren, String)> {
    let step = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    let edit = json!({ "path": "note.txt", "old": "one", "new": "two" });
    let make = json!({ "path": "other.txt", "content": "new\n" });
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "created other.txt", "reply":
                { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "tool", "contains": "changed note.txt", "reply": step("e2", "create_file", make) },
            { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", edit) },
            { "role": "user", "reply": step("r1", "read_file", json!({ "path": "note.txt" })) }
        ])
        .to_string(),
    )?;
    fs::write(ren.work().join("note.txt"), "one\n")?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    let finished = ren.json(&["--json", "run", "main", "change it"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?.to_owned();
    Ok((ren, run))
}

#[test]
fn an_undo_cut_off_by_a_crash_says_what_it_left_and_why() -> TestResult {
    let (ren, run) = changed()?;
    ren.ok(&["apply", &run])?;
    ren.ok(&["shutdown"])?;
    assert!(
        ren.command(&["memory"])
            .env("REN_CRASH_EDIT", "filled")
            .output()?
            .status
            .success()
    );
    assert!(undo(&ren, &run)?.is_empty(), "undo never crashed");
    ren.kill_daemon()?;
    fs::write(ren.work().join("note.txt"), "mine\n")?;
    let again = ren
        .command(&["memory"])
        .env("REN_CRASH_EDIT", "swapped")
        .output()?;
    assert!(!again.status.success(), "the recovery never crashed");
    ren.kill_daemon()?;

    let told = String::from_utf8(ren.command(&["inspect", &run]).output()?.stdout)?;
    assert!(told.contains("Ren stopped while undoing"), "{told}");
    assert!(told.contains("note.txt"), "{told}");
    assert_eq!(fs::read_to_string(ren.work().join("note.txt"))?, "mine\n");
    assert!(!ren.work().join("other.txt").exists());
    let later = String::from_utf8(ren.command(&["inspect", &run]).output()?.stdout)?;
    assert!(!later.contains("Ren stopped while"), "told twice: {later}");
    sound(&ren, "cut undo")
}

#[test]
fn an_apply_that_cannot_be_finished_after_a_crash_says_so() -> TestResult {
    let (ren, run) = changed()?;
    ren.ok(&["shutdown"])?;
    let cut = ren
        .command(&["apply", &run])
        .env("REN_CRASH_EDIT", "filled")
        .output()?;
    assert!(!cut.status.success(), "it never crashed");
    ren.kill_daemon()?;
    let before = fs::metadata(ren.work())?.permissions();
    fs::set_permissions(ren.work(), fs::Permissions::from_mode(0o500))?;
    let told = ren.command(&["inspect", &run]).output();
    fs::set_permissions(ren.work(), before)?;
    let told = String::from_utf8(told?.stdout)?;
    assert!(told.contains("Ren stopped while applying"), "{told}");
    assert!(told.contains("Left as they are: note.txt"), "{told}");
    assert_eq!(fs::read_to_string(ren.work().join("note.txt"))?, "one\n");
    assert!(!ren.work().join("other.txt").exists());
    sound(&ren, "cut apply")
}

fn undo(ren: &Ren, run: &str) -> TestResult<Vec<u8>> {
    use protocol::{PROTOCOL_VERSION, Request, RequestEnvelope, encode};
    let mut stream = std::os::unix::net::UnixStream::connect(ren.data().join("rend.sock"))?;
    stream.write_all(&encode(&RequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "00000000-0000-0000-0000-000000000007".parse()?,
        request: Request::Undo { run: run.parse()? },
    })?)?;
    stream.set_read_timeout(Some(DEADLINE))?;
    let mut frame = Vec::new();
    BufReader::new(stream).read_until(b'\n', &mut frame)?;
    Ok(frame)
}

fn sound(ren: &Ren, moment: &str) -> TestResult {
    let db = rusqlite::Connection::open(ren.data().join("ren.db"))?;
    let found: String = db.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    assert_eq!(found, "ok", "{moment}");
    Ok(())
}

#[test]
fn inspect_shows_everything_apply_would_write() -> TestResult {
    let step = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    let edit = json!({ "path": "note.txt", "old": "one", "new": "two" });
    let make = json!({ "path": "other.txt", "content": "new\n" });
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "created other.txt", "reply":
                { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "tool", "contains": "changed note.txt", "reply":
                { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "tool", "contains": "one", "reply": step("e1", "edit_file", edit) },
            { "role": "user", "contains": "add a file", "reply": step("e2", "create_file", make) },
            { "role": "user", "reply": step("r1", "read_file", json!({ "path": "note.txt" })) }
        ])
        .to_string(),
    )?;
    fs::write(ren.work().join("note.txt"), "one\nstays\n")?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    ren.json(&["--json", "run", "main", "change it"])?;
    let finished = ren.json(&["--json", "run", "main", "add a file"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?.to_owned();
    let told = String::from_utf8(ren.command(&["inspect", &run]).output()?.stdout)?;
    for shown in ["note.txt", "+two", "other.txt", "+new"] {
        assert!(told.contains(shown), "{shown}: {told}");
    }
    Ok(())
}

#[test]
fn the_receipt_prints_and_exports_without_your_words_or_folders() -> TestResult {
    let step = |id: &str, name: &str, arguments: Value| {
        json!({ "response": { "finish_reason": "tool_calls",
            "tool_calls": [{ "id": id, "name": name, "arguments": arguments }] } })
    };
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    let made = ren.work().join("other.txt");
    let noted = json!({ "choices": [
        { "choice": format!("put it in {}", made.display()), "quote": "add the second file",
          "why": "token=ghp_0123456789abcdefghijklmnopqrstuvwxyz" } ] });
    let make = json!({ "path": "other.txt", "content": "new\n" });
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "created other.txt", "reply":
                { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "tool", "contains": "noted", "reply": step("e1", "create_file", make) },
            { "role": "user", "reply": step("n1", "note_decision", noted) }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?.to_owned();
    ren.ok(&["settings", "--script", &script, "--no-verify"])?;
    let finished = ren.json(&["--json", "run", "main", "please add the second file"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?.to_owned();
    let printed = |args: &[&str]| -> Result<String, Box<dyn std::error::Error>> {
        Ok(String::from_utf8(ren.command(args).output()?.stdout)?)
    };
    let told = printed(&["inspect", &run])?;
    for shown in [
        "REN'S CHECKS:",
        "It did not check",
        "TESTS AND COMMANDS:",
        "THE MODEL'S OWN ACCOUNT, NOT CHECKED:",
        "(quotes you)",
        "your words",
        "COST:",
        "+new",
    ] {
        assert!(told.contains(shown), "{shown}: {told}");
    }
    let plain = printed(&["inspect", &run, "--markdown"])?;
    for shown in [
        "## Changed",
        "`other.txt`",
        "## Ren's checks",
        "## The model's own account, not checked",
        "put it in ./other.txt",
        "## Cost",
    ] {
        assert!(plain.contains(shown), "{shown}: {plain}");
    }
    let folder = ren.work().display().to_string();
    assert!(!told.contains("ghp_0123456789"), "{told}");
    assert!(
        !plain.contains("add the second file")
            && !plain.contains("ghp_0123456789")
            && !plain.contains(&folder),
        "{plain}"
    );
    let quoted = printed(&["inspect", &run, "--markdown", "--quotes"])?;
    assert!(
        quoted.contains("your words: \"add the second file\""),
        "{quoted}"
    );
    Ok(())
}
