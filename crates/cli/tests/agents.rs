//! Drives the real `ren` and `rend` binaries. Run through `cargo test --workspace`,
//! which builds both.

use protocol::{AgentName, Role};
use runtime::{paths::DataDir, storage::Database};
use serde_json::{Value, json};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const DEADLINE: Duration = Duration::from_secs(20);

fn fixture(path: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(path)
}

/// A private data directory and workspace; its daemon is killed on drop.
struct Ren {
    temp: TempDir,
}

impl Ren {
    fn new() -> TestResult<Self> {
        Self::at(tempfile::tempdir()?)
    }

    fn at(temp: TempDir) -> TestResult<Self> {
        let ren = Self { temp };
        fs::create_dir(ren.work())?;
        fs::copy(
            fixture("example/storage.toml"),
            ren.work().join("storage.toml"),
        )?;
        Ok(ren)
    }

    fn work(&self) -> PathBuf {
        self.temp.path().join("work")
    }

    fn data(&self) -> PathBuf {
        self.temp.path().join("data")
    }

    fn command(&self, arguments: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ren"));
        command
            .env_clear()
            .env("HOME", self.temp.path())
            .env("REN_DATA_DIR", self.data())
            .current_dir(self.work())
            .stdin(Stdio::null())
            .args(arguments);
        command
    }

    fn run(&self, arguments: &[&str]) -> TestResult<Output> {
        Ok(self.command(arguments).output()?)
    }

    /// Runs a command that must succeed and returns its stdout.
    fn ok(&self, arguments: &[&str]) -> TestResult<String> {
        let output = self.run(arguments)?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("{arguments:?}: {} {stderr}", output.status).into());
        }
        Ok(String::from_utf8(output.stdout)?)
    }

    fn json(&self, arguments: &[&str]) -> TestResult<Value> {
        Ok(serde_json::from_str(&self.ok(arguments)?)?)
    }

    fn code(&self, arguments: &[&str]) -> TestResult<Option<i32>> {
        Ok(self.run(arguments)?.status.code())
    }

    fn pid(&self) -> TestResult<Option<String>> {
        let report = String::from_utf8(self.run(&["doctor"])?.stdout)?;
        Ok(report
            .split("pid ")
            .nth(1)
            .and_then(|rest| rest.split(',').next())
            .map(str::to_owned))
    }

    /// SIGKILL, so nothing gets a chance to clean up.
    fn kill_daemon(&self) -> TestResult {
        if let Some(pid) = self.pid()? {
            Command::new("kill").args(["-KILL", &pid]).status()?;
            let deadline = Instant::now() + DEADLINE;
            while self.pid()?.as_ref() == Some(&pid) {
                assert!(Instant::now() < deadline, "daemon survived");
                thread::sleep(Duration::from_millis(20));
            }
        }
        Ok(())
    }

    /// Stored conversation of `main`; the daemon must be stopped.
    fn history(&self) -> TestResult<Vec<(Role, String, Vec<String>)>> {
        self.history_of("main")
    }

    fn history_of(&self, agent: &str) -> TestResult<Vec<(Role, String, Vec<String>)>> {
        let lock = DataDir::resolve(Some(self.data()), |_| None)?.lock()?;
        let (mut database, _) = Database::open(&lock)?;
        let workspace = database.resolve(&fs::canonicalize(self.work())?, true)?;
        Ok(database
            .conversation(workspace.id, &AgentName::try_from(agent.to_owned())?)?
            .into_iter()
            .map(|m| (m.role, m.content, m.tools))
            .collect())
    }
}

impl Drop for Ren {
    fn drop(&mut self) {
        let _ = self.kill_daemon();
    }
}

fn use_mock(ren: &Ren) -> TestResult {
    let script = fixture("mock/read-document.json");
    ren.ok(&[
        "settings",
        "--script",
        &script.to_string_lossy(),
        "--no-verify",
    ])?;
    Ok(())
}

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
    let team = ren.json(&["team", "list", "--json"])?;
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

    // From an unregistered directory the default workspace applies.
    let elsewhere = ren.temp.path().join("elsewhere");
    fs::create_dir(&elsewhere)?;
    let output = ren
        .command(&["team", "list"])
        .current_dir(elsewhere)
        .output()?;
    assert!(String::from_utf8(output.stdout)?.contains("@sora"));
    Ok(())
}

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

/// A scripted OpenAI-compatible server. Each request is reported, then answered with the
/// next reply; `None` holds the connection open without answering.
fn fake_model(replies: Vec<Option<Value>>) -> TestResult<(String, mpsc::Receiver<Value>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    let (requests, received) = mpsc::channel();
    thread::spawn(move || {
        let mut held = Vec::new();
        for reply in replies {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let Ok((body, mut stream)) = read_request(stream) else {
                return;
            };
            if requests.send(body).is_err() {
                return;
            }
            match reply {
                Some(delta) => {
                    let finish = if delta["tool_calls"].is_null() {
                        "stop"
                    } else {
                        "tool_calls"
                    };
                    let chunk = json!({"choices": [{"delta": delta, "finish_reason": finish}]});
                    let sse = format!("data: {chunk}\n\ndata: [DONE]\n\n");
                    // The client may already be gone.
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
                         Content-Length: {}\r\nConnection: close\r\n\r\n{sse}",
                        sse.len()
                    );
                }
                None => held.push(stream),
            }
        }
        // Keeps unanswered connections open for the rest of the test.
        thread::sleep(DEADLINE * 3);
        drop(held);
    });
    Ok((endpoint, received))
}

fn read_request(stream: TcpStream) -> TestResult<(Value, TcpStream)> {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            return Err("closed".into());
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse()?;
        }
        if line == "\r\n" {
            break;
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    Ok((serde_json::from_slice(&body)?, reader.into_inner()))
}

fn use_endpoint(ren: &Ren, endpoint: &str) -> TestResult {
    ren.ok(&[
        "settings",
        "--model",
        "fake",
        "--endpoint",
        endpoint,
        "--no-verify",
    ])?;
    Ok(())
}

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
fn the_context_of_a_task_is_shown_as_recorded_until_forgotten() -> TestResult {
    let (endpoint, requests) = fake_model(vec![Some(json!({"content": "marlin"}))])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["memory", "learning", "off"])?;
    ren.ok(&["memory", "add", "The staging host is marlin"])?;
    ren.ok(&["which staging host do we use?"])?;
    let sent = requests.recv_timeout(DEADLINE)?;
    let run = ren.json(&["work", "--json"])?["runs"][0]["id"]
        .as_str()
        .ok_or("no run")?
        .to_owned();

    let view = ren.json(&["inspect", &run, "--context", "--json"])?["context"].clone();
    assert_eq!(view["call"], 1);
    assert_eq!(view["reserved_output"], sent["max_tokens"]);
    let kinds: Vec<&str> = view["blocks"]
        .as_array()
        .ok_or("no blocks")?
        .iter()
        .filter_map(|block| block["kind"].as_str())
        .collect();
    assert_eq!(kinds, ["instructions", "tools", "note", "request"]);
    assert_eq!(view["blocks"][2]["why"], "shares words with the request");
    assert!(
        ren.ok(&["inspect", &run, "--context"])?
            .contains("host is marlin")
    );

    let found = ren.json(&["memory", "search", "marlin", "--json"])?;
    let id = found["memories"]
        .as_array()
        .and_then(|notes| notes.iter().find(|n| n["kind"] == "fact"))
        .and_then(|note| note["id"].as_str())
        .ok_or("not found")?;
    ren.ok(&["memory", "forget", &id[id.len() - 8..], "--yes"])?;
    let after = ren.json(&["inspect", &run, "--context", "--json"])?["context"].clone();
    assert_eq!(after["blocks"][2]["state"], "withdrawn");
    assert!(!after.to_string().contains("host is marlin"), "{after}");
    Ok(())
}

#[test]
fn an_attached_file_is_sent_rechecked_and_resent_when_it_changes() -> TestResult {
    let answer = json!({"content": "noted"});
    let (endpoint, requests) = fake_model(vec![None, Some(answer.clone()), Some(answer)])?;
    let ren = Ren::new()?;
    fs::write(
        ren.work().join("note.toml"),
        "first\nvalue = \"original\"\nlast",
    )?;
    use_endpoint(&ren, &endpoint)?;

    for refused in [
        "read @note.toml#9",
        "read @.env.local",
        "read @../outside.txt",
    ] {
        let output = ren.run(&[refused])?;
        assert_eq!(output.status.code(), Some(2), "{refused}");
        assert!(String::from_utf8(output.stderr)?.contains("cannot attach"));
    }
    ren.ok(&["run", "main", "explain @note.toml#2", "--detach"])?;
    let first = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(
        first.contains("original") && !first.contains("above-the-range"),
        "{first}"
    );
    ren.kill_daemon()?;
    fs::write(
        ren.work().join("note.toml"),
        "first\nvalue = \"changed\"\nlast",
    )?;
    ren.ok(&["work"])?;
    let second = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(second.contains("original"), "{second}");
    let third = requests.recv_timeout(DEADLINE)?.to_string();
    assert!(
        third.contains("changed") && !third.contains("original"),
        "{third}"
    );
    Ok(())
}

#[test]
fn memory_survives_a_killed_daemon_and_is_managed_from_the_command_line() -> TestResult {
    let learned = json!({"memories": [{"kind": "fact", "content": "The staging host is marlin",
        "quote": "staging host is called marlin", "topics": ["deploy"]}]});
    let (endpoint, requests) = fake_model(vec![
        Some(json!({"content": "noted"})),
        Some(json!({"content": learned.to_string()})),
        Some(json!({"content": "marlin"})),
    ])?;
    let ren = Ren::new()?;
    use_endpoint(&ren, &endpoint)?;
    ren.ok(&["memory", "add", "--rule", "Always answer briefly"])?;

    ren.ok(&["our staging host is called marlin"])?;
    let first = requests.recv_timeout(DEADLINE)?;
    let system = first["messages"][0]["content"].as_str().ok_or("system")?;
    assert!(system.contains("Always answer briefly"), "{system}");
    // A local model learns by itself afterwards, with no tools.
    let extraction = requests.recv_timeout(DEADLINE)?;
    assert!(extraction["tools"].is_null(), "{extraction}");

    let deadline = Instant::now() + DEADLINE;
    while !ren.ok(&["memory"])?.contains("The staging host is marlin") {
        assert!(Instant::now() < deadline, "never learned");
        thread::sleep(Duration::from_millis(50));
    }
    ren.kill_daemon()?;
    ren.ok(&["which staging host do we use?"])?;
    let later = requests.recv_timeout(DEADLINE)?;
    let asked = later["messages"]
        .as_array()
        .and_then(|m| m.last())
        .and_then(|m| m["content"].as_str())
        .ok_or("no question")?;
    assert!(
        asked.contains("[fact, noted by an agent] The staging host is marlin"),
        "{asked}"
    );

    let found = ren.json(&["memory", "search", "marlin", "--json"])?;
    let note = found["memories"]
        .as_array()
        .and_then(|notes| notes.iter().find(|n| n["kind"] == "fact"))
        .ok_or("not found")?;
    let id = note["id"].as_str().ok_or("no id")?;
    let short = &id[id.len() - 8..];
    ren.ok(&["memory", "correct", short, "The staging host is tuna"])?;
    let detail = ren.ok(&["memory", "inspect", short])?;
    assert!(detail.contains("staging host is called marlin"), "{detail}");
    assert!(detail.contains("The staging host is tuna"), "{detail}");
    // Nothing is erased without being told twice.
    assert_eq!(ren.code(&["memory", "forget", short])?, Some(2));
    ren.ok(&["memory", "forget", short, "--yes"])?;
    let left = ren.ok(&["memory", "search", "tuna marlin", "--history"])?;
    assert!(!left.contains("staging host is"), "{left}");
    assert!(ren.ok(&["memory", "learning"])?.starts_with("learning on"));
    assert!(
        ren.ok(&["memory", "learning", "off"])?
            .starts_with("learning off")
    );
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
    assert!(ren.ok(&["resume", run])?.contains("total is 42"));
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
        assert!(ren.ok(&["resume", run.trim()])?.contains("ok"));
    }
    assert_eq!(most.load(SeqCst), 1);
    Ok(())
}

#[test]
fn shutdown_pauses_unfinished_work_and_it_resumes() -> TestResult {
    let (endpoint, requests) = fake_model(vec![None, Some(json!({"content": "resumed"}))])?;
    let ren = Ren::new()?;
    // Stopping nothing neither fails nor starts a daemon.
    assert_eq!(ren.ok(&["shutdown"])?, "the daemon is not running\n");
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

/// Release-build baseline and regression ceilings. Ceilings are several times the recorded
/// baseline so that only real regressions fail.
///
/// `cargo test --release -p cli --test agents -- --ignored --nocapture`
#[test]
#[ignore = "benchmark; run in release before a release gate"]
fn performance_budgets() -> TestResult {
    const HISTORY: usize = 300;
    // On the build disk: /tmp is often memory-backed, which would hide the cost of fsync.
    let ren = Ren::at(tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR"))?)?;
    let timed = |arguments: &[&str]| -> TestResult<Duration> {
        let start = Instant::now();
        ren.ok(arguments)?;
        Ok(start.elapsed())
    };
    let median = |mut samples: Vec<Duration>| {
        samples.sort();
        samples[samples.len() / 2]
    };
    let repeat = |times: usize, arguments: &[&str]| -> TestResult<Duration> {
        let samples = (0..times)
            .map(|_| timed(arguments))
            .collect::<TestResult<Vec<_>>>()?;
        Ok(median(samples))
    };

    let mut cold = Vec::new();
    for _ in 0..10 {
        cold.push(timed(&["team", "list"]).or_else(|_| {
            use_mock(&ren)?;
            timed(&["team", "list"])
        })?);
        ren.kill_daemon()?;
    }
    let cold = median(cold);
    let warm = repeat(30, &["work"])?;

    let socket = ren.data().join("rend.sock");
    let status = protocol::encode(&protocol::RequestEnvelope {
        version: protocol::PROTOCOL_VERSION,
        request_id: "00000000-0000-0000-0000-000000000007".parse()?,
        request: protocol::Request::Status,
    })?;
    let mut round_trips = Vec::new();
    for _ in 0..500 {
        let start = Instant::now();
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
        stream.write_all(&status)?;
        BufReader::new(stream).read_until(b'\n', &mut Vec::new())?;
        round_trips.push(start.elapsed());
    }
    let ipc = median(round_trips);

    let task = "please note this ".repeat(60);
    let fresh = repeat(20, &[&task])?;
    for _ in 20..HISTORY {
        ren.ok(&[&task])?;
    }
    let long = repeat(20, &[&task])?;
    let listing = repeat(30, &["work", "--json"])?;
    let ask = |request: protocol::Request| -> TestResult<(Duration, serde_json::Value)> {
        let line = protocol::encode(&protocol::RequestEnvelope {
            version: protocol::PROTOCOL_VERSION,
            request_id: "00000000-0000-0000-0000-000000000008".parse()?,
            request,
        })?;
        let start = Instant::now();
        let mut stream = std::os::unix::net::UnixStream::connect(&socket)?;
        stream.write_all(&line)?;
        let mut reply = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut reply)?;
        Ok((start.elapsed(), serde_json::from_slice(&reply)?))
    };
    let (_, found) = ask(protocol::Request::Resolve {
        directory: ren.temp.path().to_path_buf(),
        explicit: false,
    })?;
    let workspace: protocol::WorkspaceId =
        serde_json::from_value(found["outcome"]["ok"]["value"]["id"].clone())
            .map_err(|e| format!("{e}: {found}"))?;
    let search = |query: &str| {
        ask(protocol::Request::Search {
            workspace,
            query: query.to_owned(),
            scope: protocol::SearchScope::Everything,
        })
    };
    let mut searches = Vec::new();
    let mut shelves = Vec::new();
    for _ in 0..20 {
        searches.push(search("note this")?.0);
        shelves.push(
            ask(protocol::Request::Sessions {
                workspace,
                query: Some("note".to_owned()),
                archived: false,
            })?
            .0,
        );
    }
    let (searching, shelving) = (median(searches), median(shelves));

    let pid = ren.pid()?.ok_or("no daemon")?;
    let proc = |file: &str| fs::read_to_string(format!("/proc/{pid}/{file}"));
    let field = |name: &str| -> TestResult<u64> {
        proc("status")?
            .lines()
            .find_map(|l| l.strip_prefix(name))
            .and_then(|rest| rest.split_whitespace().next()?.parse().ok())
            .ok_or_else(|| name.into())
    };
    let ticks = || -> TestResult<u64> {
        let stat = proc("stat")?;
        let fields = stat.rsplit(')').next().ok_or("stat")?;
        let mut fields = fields.split_whitespace().skip(11);
        let mut next = || fields.next().and_then(|f| f.parse::<u64>().ok());
        Ok(next().ok_or("utime")? + next().ok_or("stime")?)
    };
    let before = ticks()?;
    thread::sleep(Duration::from_secs(5));
    let idle_ticks = ticks()? - before;
    let (rss, peak, threads) = (field("VmRSS:")?, field("VmHWM:")?, field("Threads:")?);
    let database: u64 = ["ren.db", "ren.db-wal"]
        .iter()
        .filter_map(|name| fs::metadata(ren.data().join(name)).ok())
        .map(|m| m.len())
        .sum();

    // Many agents: scheduling cost with a model that takes no time, then the cost of rest.
    const AGENTS: usize = 100;
    for n in 0..AGENTS {
        ren.ok(&["new", &format!("agent{n}"), "waits"])?;
    }
    let rss_before = field("VmRSS:")?;
    let start = Instant::now();
    let mut last = String::new();
    for round in 0..3 {
        for n in 0..AGENTS {
            let agent = format!("agent{n}");
            last = ren.ok(&["run", &agent, "--detach", &format!("round {round}")])?;
        }
    }
    let submitted = start.elapsed();
    while ren.json(&["inspect", last.trim(), "--json"])?["report"]["run"]["status"] != "completed" {
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "scheduler stalled"
        );
        thread::sleep(Duration::from_millis(5));
    }
    let drained = start.elapsed();
    thread::sleep(Duration::from_secs(1));
    let wakeups = || -> TestResult<u64> {
        let mut total = 0;
        for task in fs::read_dir(format!("/proc/{pid}/task"))? {
            let status = fs::read_to_string(task?.path().join("status"))?;
            total += status
                .lines()
                .find_map(|l| l.strip_prefix("voluntary_ctxt_switches:"))
                .and_then(|rest| rest.trim().parse::<u64>().ok())
                .unwrap_or(0);
        }
        Ok(total)
    };
    let (ticks_before, wakes_before) = (ticks()?, wakeups()?);
    thread::sleep(Duration::from_secs(5));
    let (rest_ticks, rest_wakes) = (ticks()? - ticks_before, wakeups()? - wakes_before);
    println!(
        "{} tasks, {AGENTS} agents  submitted {submitted:?}, done {drained:?}",
        3 * AGENTS
    );
    println!(
        "rss before / at rest  {rss_before} / {} KiB",
        field("VmRSS:")?
    );
    println!("rest 5 s: ticks / wakeups  {rest_ticks} / {rest_wakes}");
    assert!(rest_ticks <= 1);

    println!("cold start            {cold:?}");
    println!("warm command          {warm:?}");
    println!("ipc round trip        {ipc:?}");
    println!("mock task, new        {fresh:?}");
    println!("mock task, {HISTORY} deep  {long:?}");
    println!("list runs             {listing:?}");
    println!("search, 320 tasks     {searching:?}");
    println!("conversation search   {shelving:?}");
    println!("rend rss / peak       {rss} / {peak} KiB");
    println!("rend threads          {threads}");
    println!("rend cpu ticks, 5 s   {idle_ticks}");
    println!("database              {} KiB", database / 1024);

    assert!(cold < Duration::from_millis(500));
    assert!(warm < Duration::from_millis(50));
    assert!(ipc < Duration::from_millis(5));
    assert!(long < Duration::from_millis(250));
    assert!(peak < 80 * 1024);
    assert!(idle_ticks <= 1);
    Ok(())
}
