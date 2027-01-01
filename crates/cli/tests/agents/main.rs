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
    os::unix::net::UnixStream,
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

mod boxed;
mod commands;
mod memory;
mod performance;
mod real_model;
mod recovery;
mod replay;
mod work;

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
            .env("REN_STEADY_RESOURCES", "1")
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
        if UnixStream::connect(self.data().join("rend.sock")).is_err() {
            return Ok(None);
        }
        let lock = fs::read_to_string(self.data().join("rend.lock"))?;
        Ok(Some(lock.trim().to_owned()))
    }

    /// SIGKILL, so nothing gets a chance to clean up.
    fn kill_daemon(&self) -> TestResult {
        let pid = self.pid()?;
        if let Some(pid) = &pid {
            Command::new("kill").args(["-KILL", pid]).status()?;
        }
        let Ok(lock) = fs::File::open(self.data().join("rend.lock")) else {
            return Ok(());
        };
        let deadline = Instant::now() + DEADLINE;
        loop {
            let now = self.pid()?;
            if now.is_some() && now != pid {
                return Ok(());
            }
            if now.is_none() && lock.try_lock().is_ok() {
                return Ok(lock.unlock()?);
            }
            assert!(Instant::now() < deadline, "daemon survived");
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Stored conversation of `main`; the daemon must be stopped.
    fn history(&self) -> TestResult<Vec<(Role, String, Vec<String>)>> {
        self.history_of("main")
    }

    fn history_of(&self, agent: &str) -> TestResult<Vec<(Role, String, Vec<String>)>> {
        let lock = DataDir::resolve(Some(self.data()), |_| None)?.lock()?;
        let (mut database, _) = Database::open(&lock)?;
        let workspace = database.resolve(&fs::canonicalize(self.work())?)?;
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
fn doctor_checks_the_model_this_folder_actually_uses() -> TestResult {
    let ren = Ren::new()?;
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let endpoint = format!("http://{}/v1", listener.local_addr()?);
    thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(&stream);
            let mut line = String::new();
            while matches!(reader.read_line(&mut line), Ok(read) if read > 2) {}
            let body = r#"{"data":[{"id":"m1:latest"}]}"#;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    let doctor = |model: &str, endpoint: &str| -> TestResult<(bool, String)> {
        ren.ok(&[
            "settings",
            "--model",
            model,
            "--endpoint",
            endpoint,
            "--no-verify",
        ])?;
        let output = ren.run(&["doctor"])?;
        Ok((output.status.success(), String::from_utf8(output.stdout)?))
    };

    let (passed, report) = doctor("m1", &endpoint)?;
    assert!(
        passed && report.contains("ok    workspace model"),
        "{report}"
    );

    assert!(
        report.contains(&format!("contacting {endpoint} with no key")),
        "{report}"
    );

    ren.ok(&[
        "settings",
        "--model",
        "m1",
        "--endpoint",
        &endpoint,
        "--api-key-env",
        "REN_TEST_KEY",
        "--no-verify",
    ])?;
    let keyed = ren
        .command(&["doctor"])
        .env("REN_TEST_KEY", "sk-not-shown")
        .output()?;
    let report = String::from_utf8(keyed.stdout)?;
    let said = format!("contacting {endpoint} with your key from $REN_TEST_KEY");
    assert!(report.contains(&said), "{report}");
    assert!(!report.contains("sk-not-shown"), "{report}");

    let (passed, report) = doctor("m2", &endpoint)?;
    assert!(!passed && report.contains("does not list m2"), "{report}");
    assert!(report.contains("/model"), "{report}");

    let (passed, report) = doctor("m1", "http://127.0.0.1:1/v1")?;
    assert!(!passed && report.contains("cannot connect"), "{report}");
    Ok(())
}
