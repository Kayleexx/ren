//! Runs the real `rend` binary against temporary data directories.

use protocol::{
    ErrorKind, Outcome, PROTOCOL_VERSION, Request, RequestEnvelope, Response, ResponseEnvelope,
    decode_response, encode,
};
use runtime::{
    paths::DataDir,
    storage::{Database, Inspection, SCHEMA_VERSION},
};
use std::{
    error::Error,
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::{fs::PermissionsExt, net::UnixStream},
    path::Path,
    process::{Child, Command, Output, Stdio},
    sync::mpsc,
    thread,
    time::Duration,
};

type TestResult<T = ()> = Result<T, Box<dyn Error>>;
const DEADLINE: Duration = Duration::from_secs(10);

fn rend(data: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_rend"));
    command
        .env_clear()
        .env("HOME", data)
        .arg("--data-dir")
        .arg(data);
    command
}

/// Killed on drop so a failing test leaves no process behind.
struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn start(data: &Path) -> TestResult<Daemon> {
    let mut daemon = Daemon(rend(data).stderr(Stdio::piped()).spawn()?);
    let stderr = daemon.0.stderr.take().ok_or("no stderr")?;
    let (ready, wait) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if line.contains(": ready pid=") {
                // The receiver is gone only if the test already gave up.
                let _ = ready.send(());
            }
        }
    });
    wait.recv_timeout(DEADLINE)?;
    Ok(daemon)
}

fn send(data: &Path, frame: &[u8]) -> TestResult<ResponseEnvelope> {
    let mut stream = UnixStream::connect(data.join("rend.sock"))?;
    stream.set_read_timeout(Some(DEADLINE))?;
    stream.write_all(frame)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    Ok(decode_response(&reply)?)
}

fn status_pid(data: &Path) -> TestResult<u32> {
    let request = RequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id: "00000000-0000-0000-0000-000000000007".parse()?,
        request: Request::Status,
    };
    let reply = send(data, &encode(&request)?)?;
    assert_eq!(reply.request_id, Some(request.request_id));
    let Outcome::Ok(Response::Status(status)) = reply.outcome else {
        return Err(format!("unexpected outcome: {:?}", reply.outcome).into());
    };
    assert_eq!(status.schema_version, SCHEMA_VERSION);
    Ok(status.pid)
}

fn mode(path: &Path) -> TestResult<u32> {
    Ok(fs::symlink_metadata(path)?.permissions().mode() & 0o777)
}

fn run_to_exit(data: &Path) -> TestResult<Output> {
    let mut child = Daemon(rend(data).stderr(Stdio::piped()).spawn()?);
    for _ in 0..1000 {
        if let Some(status) = child.0.try_wait()? {
            let mut stderr = Vec::new();
            child
                .0
                .stderr
                .take()
                .ok_or("no stderr")?
                .read_to_end(&mut stderr)?;
            return Ok(Output {
                status,
                stdout: Vec::new(),
                stderr,
            });
        }
        thread::sleep(Duration::from_millis(10));
    }
    Err("rend did not exit".into())
}

#[test]
fn clean_install_needs_no_setup_and_restricts_access() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("fresh/data");
    let _daemon = start(&data)?;

    assert_eq!(mode(&data)?, 0o700);
    for file in ["ren.db", "ren.db-wal", "rend.lock", "rend.sock"] {
        assert_eq!(mode(&data.join(file))?, 0o600, "{file}");
    }
    status_pid(&data)?;
    let directory = DataDir::resolve(Some(data), |_| None)?;
    assert_eq!(
        Database::inspect(&directory.database_path())?,
        Inspection::Current
    );
    Ok(())
}

#[test]
fn second_daemon_cannot_take_ownership() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let first = start(&data)?;

    let second = run_to_exit(&data)?;
    assert_eq!(second.status.code(), Some(1));
    assert!(String::from_utf8(second.stderr)?.contains("already owns"));
    assert_eq!(status_pid(&data)?, first.0.id());
    Ok(())
}

#[test]
fn restart_after_kill_recovers_the_lock_and_stale_socket() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    drop(start(&data)?);
    assert!(data.join("rend.sock").exists(), "SIGKILL leaves the socket");

    let second = start(&data)?;
    assert_eq!(status_pid(&data)?, second.0.id());
    Ok(())
}

#[test]
fn sigterm_shuts_down_cleanly() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let mut daemon = start(&data)?;
    let killed = Command::new("kill")
        .arg(daemon.0.id().to_string())
        .status()?;
    assert!(killed.success());
    assert!(daemon.0.wait()?.success());
    assert!(!data.join("rend.sock").exists());
    Ok(())
}

#[test]
fn removing_the_data_directory_stops_the_daemon() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let mut daemon = start(&data)?;
    fs::remove_dir_all(&data)?;
    let (done, exited) = mpsc::channel();
    let waiter = thread::spawn(move || {
        let status = daemon.0.wait();
        let _ = done.send(());
        status
    });
    exited.recv_timeout(DEADLINE)?;
    assert!(waiter.join().map_err(|_| "waiter panicked")??.success());
    Ok(())
}

#[test]
fn bad_requests_get_a_typed_error_and_the_daemon_survives() -> TestResult {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let daemon = start(&data)?;

    for frame in [&b"garbage\n"[..], b"{\"version\":99}\n"] {
        let reply = send(&data, frame)?;
        assert!(matches!(
            reply.outcome,
            Outcome::Error(error) if error.kind == ErrorKind::Protocol
        ));
    }
    // A client that connects and says nothing must not block others.
    let _idle = UnixStream::connect(data.join("rend.sock"))?;
    assert_eq!(status_pid(&data)?, daemon.0.id());
    Ok(())
}

#[test]
fn invalid_config_stops_startup_before_touching_data() -> TestResult {
    let temp = tempfile::tempdir()?;
    let config = temp.path().join(".config/ren/config.toml");
    fs::create_dir_all(config.parent().ok_or("no parent")?)?;
    fs::write(&config, "[model]\nprovider = \"unknown\"\n")?;
    let data = temp.path().join("data");

    let mut command = rend(&data);
    command.env("HOME", temp.path());
    let output = command.output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(!data.exists());
    Ok(())
}
