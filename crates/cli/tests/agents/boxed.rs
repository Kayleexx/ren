use super::*;

#[test]
fn a_command_downloads_through_the_daemon_and_from_nowhere_else() -> TestResult {
    if !Path::new("/usr/bin/bwrap").exists() && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        return Ok(());
    }
    let registry = TcpListener::bind("127.0.0.1:0")?;
    let address = registry.local_addr()?.to_string();
    thread::spawn(move || {
        for mut stream in registry.incoming().flatten() {
            let _ = stream.read(&mut [0; 512]);
            let _ = stream.write_all(b"package-bytes\n");
        }
    });
    let line = format!(
        "bash -c 'ask() {{ exec 3<>/dev/tcp/127.0.0.1/3128; \
         printf \"CONNECT %s HTTP/1.1\\r\\n\\r\\nget\\n\" \"$1\" >&3; timeout 5 cat <&3; }}; \
         ask example.com:443; ask {address}; echo \"proxy=$HTTPS_PROXY\"'"
    );
    let asked = |id: &str, command: &str| {
        json!({ "response": { "finish_reason": "tool_calls", "tool_calls": [{ "id": id,
            "name": "run_command",
            "arguments": { "command": command, "packages": true } }] } })
    };
    let done = |text: &str| json!({ "response": { "content": text, "finish_reason": "stop" } });
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "has asked the user", "reply": done("waiting") },
            { "role": "tool", "contains": "again", "seen": "403 Forbidden by Ren",
              "reply": done("downloaded") },
            { "role": "tool", "contains": "package-bytes", "reply": asked("c2", "echo again") },
            { "role": "tool", "reply": done("did not download") },
            { "role": "user", "contains": "allowed the package download", "seen": "package-bytes",
              "reply": asked("c2", "echo again") },
            { "role": "user", "reply": asked("c1", &line) }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    let started = ren
        .command(&["settings", "--script", script, "--no-verify"])
        .env("REN_TEST_REGISTRY", &address)
        .output()?;
    assert!(started.status.success(), "{started:?}");
    let blocked = ren.run(&["--json", "run", "main", "get it"])?;
    assert_eq!(blocked.status.code(), Some(3), "it did not ask first");
    let questions: Value = serde_json::from_slice(&blocked.stdout)?;
    let question = &questions["blocked"][0];
    let operation = question["operation"].as_str().ok_or("no question")?;
    let run = question["run"].as_str().ok_or("no run")?;
    assert!(
        !ren.run(&["approve", operation, "--always"])?
            .status
            .success()
    );
    ren.ok(&["approve", operation])?;
    let again = ren.run(&["--json", "continue", run])?;
    assert_eq!(
        again.status.code(),
        Some(3),
        "the next download did not ask"
    );
    let questions: Value = serde_json::from_slice(&again.stdout)?;
    let second = &questions["blocked"][0];
    assert_eq!(second["exposed"], true, "{questions}");
    let second = second["operation"].as_str().ok_or("no question")?;
    assert!(!ren.run(&["approve", second, "--always"])?.status.success());
    ren.ok(&["approve", second])?;
    let finished = ren.ok(&["continue", run])?;
    assert!(finished.contains("downloaded"), "{finished}");
    Ok(())
}

#[test]
fn a_review_larger_than_one_message_still_opens() -> TestResult {
    if !Path::new("/usr/bin/bwrap").exists() && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        return Ok(());
    }
    let line = "for i in $(seq 10 49); do seq 1 8000 > f$i.txt; done; echo made";
    let ren = Ren::new()?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "made",
              "reply": { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "user", "reply": { "response": { "finish_reason": "tool_calls",
                "tool_calls": [{ "id": "c1", "name": "run_command",
                    "arguments": { "command": line } }] } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    ren.ok(&["settings", "--script", script, "--no-verify"])?;
    ren.ok(&["permissions", "main", "run_command", "allow"])?;
    let finished = ren.json(&["--json", "run", "main", "make them"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?;
    let shown = ren.ok(&["inspect", run])?;
    assert!(shown.len() > 1024 * 1024, "{}", shown.len());
    assert!(
        shown.contains("f49.txt") && shown.contains("+8000"),
        "cut short"
    );
    ren.ok(&["apply", run])?;
    assert_eq!(
        fs::read_to_string(ren.work().join("f49.txt"))?
            .lines()
            .count(),
        8000
    );
    Ok(())
}

#[test]
fn ignored_build_output_takes_no_room_from_the_files_you_keep() -> TestResult {
    if !Path::new("/usr/bin/bwrap").exists() && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        return Ok(());
    }
    let line = "mkdir out && truncate -s 524287990 out/big && echo hello hello > z.txt; echo made";
    let ren = Ren::new()?;
    fs::write(ren.work().join(".gitignore"), "/out/\n")?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "made",
              "reply": { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "user", "reply": { "response": { "finish_reason": "tool_calls",
                "tool_calls": [{ "id": "c1", "name": "run_command",
                    "arguments": { "command": line } }] } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    ren.ok(&["settings", "--script", script, "--no-verify"])?;
    ren.ok(&["permissions", "main", "run_command", "allow"])?;
    let finished = ren.json(&["--json", "run", "main", "make them"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?;
    let shown = ren.ok(&["inspect", run])?;
    assert!(!shown.contains("not all files kept"), "{shown}");
    ren.ok(&["apply", run])?;
    assert_eq!(
        fs::read_to_string(ren.work().join("z.txt"))?,
        "hello hello\n"
    );
    Ok(())
}

fn ran(ignored: &str, line: &str) -> Result<Option<(Ren, String)>, Box<dyn std::error::Error>> {
    if !Path::new("/usr/bin/bwrap").exists() && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        return Ok(None);
    }
    let ren = Ren::new()?;
    fs::write(ren.work().join(".gitignore"), ignored)?;
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "made",
              "reply": { "response": { "content": "done", "finish_reason": "stop" } } },
            { "role": "user", "reply": { "response": { "finish_reason": "tool_calls",
                "tool_calls": [{ "id": "c1", "name": "run_command",
                    "arguments": { "command": line } }] } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    ren.ok(&["settings", "--script", script, "--no-verify"])?;
    ren.ok(&["permissions", "main", "run_command", "allow"])?;
    let finished = ren.json(&["--json", "run", "main", "make them"])?;
    let run = finished["run"]["id"].as_str().ok_or("no task")?.to_owned();
    Ok(Some((ren, run)))
}

#[test]
fn ignored_files_past_the_limit_do_not_hide_later_changes() -> TestResult {
    let line =
        "mkdir deps && (cd deps && seq 1 100005 | xargs touch) && echo kept > z.txt; echo made";
    let Some((ren, run)) = ran("/deps/\n", line)? else {
        return Ok(());
    };
    ren.ok(&["apply", &run])?;
    assert_eq!(fs::read_to_string(ren.work().join("z.txt"))?, "kept\n");
    Ok(())
}

#[test]
fn an_ignore_rule_does_not_silence_what_was_written_to_git() -> TestResult {
    let line = "mkdir .git && echo made > .git/note; echo made";
    let Some((ren, run)) = ran(".*\n!.gitignore\n", line)? else {
        return Ok(());
    };
    let shown = ren.ok(&["inspect", &run])?;
    assert!(shown.contains("not all files kept"), "{shown}");
    Ok(())
}

#[test]
fn an_empty_new_build_folder_is_not_called_files() -> TestResult {
    let Some((ren, run)) = ran("", "mkdir -p dist/a && echo x > app.py; echo made")? else {
        return Ok(());
    };
    let shown = ren.ok(&["inspect", &run])?;
    assert!(!shown.contains("build output"), "{shown}");
    Ok(())
}

#[test]
fn a_cache_folder_at_the_limit_does_not_silence_the_warning() -> TestResult {
    let line = "mkdir Gen && (cd Gen && seq 1 99999 | xargs mkdir) && mkdir __pycache__ \
                && echo kept > z.txt; echo made";
    let Some((ren, run)) = ran("", line)? else {
        return Ok(());
    };
    let shown = ren.ok(&["inspect", &run])?;
    assert!(shown.contains("not all files kept"), "{shown}");
    Ok(())
}

#[test]
fn a_command_cannot_reach_the_daemon_or_its_database() -> TestResult {
    if !Path::new("/usr/bin/bwrap").exists() && std::env::var_os("REN_SANDBOX_REQUIRED").is_none() {
        return Ok(());
    }
    if !Path::new("/usr/bin/python3").exists() {
        return Ok(());
    }
    let ren = Ren::at(tempfile::tempdir_in("/var/tmp")?)?;
    let home = tempfile::tempdir_in("/var/tmp")?;
    let data = ren.data();
    let line = format!(
        "python3 -I -c 'import socket, sys\ns = socket.socket(socket.AF_UNIX)\ntry:\n    \
         s.connect(sys.argv[1]); print(\"reached\")\nexcept OSError:\n    print(\"no socket\")' \
         {0:?}; test -e {1:?} || echo no database",
        data.join("rend.sock"),
        data.join("ren.db")
    );
    let script = ren.temp.path().join("script.json");
    fs::write(
        &script,
        json!([
            { "role": "tool", "contains": "no socket\nno database",
              "reply": { "response": { "content": "shut out", "finish_reason": "stop" } } },
            { "role": "tool", "contains": "Ren's own folder is inside the project",
              "reply": { "response": { "content": "refused", "finish_reason": "stop" } } },
            { "role": "user", "reply": { "response": { "finish_reason": "tool_calls",
                "tool_calls": [{ "id": "c1", "name": "run_command",
                    "arguments": { "command": line } }] } } }
        ])
        .to_string(),
    )?;
    let script = script.to_str().ok_or("path")?;
    let around = ren.temp.path().to_path_buf();
    for (folder, expected) in [(ren.work(), "shut out"), (around, "refused")] {
        let ok = |arguments: &[&str]| -> TestResult<String> {
            let mut command = ren.command(arguments);
            let done = command
                .env("HOME", home.path())
                .current_dir(&folder)
                .output()?;
            assert!(done.status.success(), "{arguments:?}: {done:?}");
            Ok(String::from_utf8(done.stdout)?)
        };
        ok(&["settings", "--script", script, "--no-verify"])?;
        ok(&["permissions", "main", "run_command", "allow"])?;
        let done = ok(&["--json", "run", "main", "probe"])?;
        let done: Value = serde_json::from_str(done.lines().next().ok_or("no answer")?)?;
        assert_eq!(done["run"]["result"], expected, "{done}");
    }
    Ok(())
}
