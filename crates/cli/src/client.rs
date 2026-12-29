//! The typed daemon client shared by commands and the terminal UI.

use protocol::{
    AgentName, DaemonStatus, ErrorBody, ErrorCategory, MAX_FRAME_BYTES, MAX_REPLY_BYTES, Outcome,
    PROTOCOL_VERSION, PlanView, ProtocolError, PullProgress, Request, RequestEnvelope, RequestId,
    Response, ResponseEnvelope, RunId, Update, WorkspaceId, decode_response, encode, revision_time,
};
use runtime::{
    id::{IdSource, SystemIds},
    paths::{DataDir, PathError},
    storage::backup::{self, Damage, Restored, Saved},
};
use std::{
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::{Instant, sleep, timeout},
};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
const ERASE_TIMEOUT: Duration = Duration::from_secs(600);
/// Verification may load a large model.
const PROBE_TIMEOUT: Duration = Duration::from_secs(420);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const CHECK_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    #[error("Ren is not running in the background")]
    NotRunning,
    #[error("cannot reach Ren in the background: {0}")]
    Io(#[from] io::Error),
    #[error("Ren in the background did not answer in time")]
    Timeout,
    #[error("{0}; after an upgrade run `ren shutdown` and retry, unfinished work resumes")]
    Protocol(#[from] ProtocolError),
    #[error("{}", .0.message)]
    Refused(ErrorBody),
    #[error("Ren in the background sent an unexpected answer")]
    Unexpected,
    #[error("rend did not start{reason}; see {log}")]
    Start { log: PathBuf, reason: String },
    #[error("{}", damaged(.0))]
    Damaged(Box<Damage>),
    #[error(transparent)]
    Path(#[from] PathError),
}

fn damaged(damage: &Damage) -> String {
    let next = match &damage.copy {
        Some(copy) => format!(
            "bring back the copy from {}. {}",
            taken(copy),
            missing(damage)
        ),
        None => "start fresh; there is no good copy".to_owned(),
    };
    format!("Ren's saved data is damaged. Run `ren` in a terminal to {next}")
}

pub(crate) fn taken(copy: &Saved) -> String {
    let at = i64::try_from(copy.taken).unwrap_or(i64::MAX);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |now| now.as_secs());
    let date = crate::when::show(at.saturating_mul(1000), &crate::when::zone());
    format!(
        "{date} ({})",
        crate::tui::ago(now.saturating_sub(copy.taken))
    )
}

pub(crate) fn missing(damage: &Damage) -> String {
    let Some(found) = damage.missing else {
        return "Work done after that would be missing. The damaged file is too broken to say how much."
            .to_owned();
    };
    let count = |number: usize, one: &str| match number {
        1 => format!("1 {one}"),
        n => format!("{n} {one}s"),
    };
    let mut lost = Vec::new();
    if found.tasks > 0 {
        lost.push(count(found.tasks, "newer task"));
    }
    if found.notes > 0 {
        lost.push(count(found.notes, "newer note"));
    }
    if found.older > 0 {
        let tasks = count(found.older, "task");
        lost.push(format!("the latest progress of {tasks}"));
    }
    match lost.split_last() {
        None => "Work done after that would be missing, but Ren sees no newer tasks or notes in the damaged file.".to_owned(),
        Some((only, [])) => format!("You would lose {only}, as far as Ren can still read."),
        Some((last, rest)) => format!(
            "You would lose {} and {last}, as far as Ren can still read.",
            rest.join(", ")
        ),
    }
}

pub(crate) fn left(why: &str) -> String {
    format!("Ren's older backups still have it. Ren will try again ({why})")
}

impl ClientError {
    pub(crate) fn category(&self) -> ErrorCategory {
        match self {
            Self::Refused(body) => body.kind.category(),
            Self::Protocol(_) | Self::Unexpected => ErrorCategory::Protocol,
            Self::Path(_) => ErrorCategory::Config,
            Self::Damaged(_) => ErrorCategory::Storage,
            Self::NotRunning | Self::Io(_) | Self::Timeout | Self::Start { .. } => {
                ErrorCategory::DaemonUnavailable
            }
        }
    }
}

pub(crate) fn new_request_id() -> RequestId {
    RequestId::new(SystemIds.next_uuid())
}

#[derive(Clone, Debug)]
pub(crate) struct Client {
    directory: DataDir,
    config: Option<PathBuf>,
}

#[derive(Debug)]
pub(crate) struct Connection {
    reader: BufReader<UnixStream>,
    request_id: RequestId,
}

impl Client {
    pub(crate) fn new(directory: DataDir, config: Option<PathBuf>) -> Self {
        Self { directory, config }
    }

    pub(crate) fn data_dir(&self) -> &Path {
        self.directory.path()
    }

    async fn connect(&self) -> Result<UnixStream, ClientError> {
        UnixStream::connect(self.directory.socket_path())
            .await
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                    ClientError::NotRunning
                }
                _ => error.into(),
            })
    }

    /// Starts `rend` in the background unless this version of it is already listening. One left
    /// by an older build is stopped first; its unfinished work resumes in the new one.
    pub(crate) async fn ensure_daemon(&self) -> Result<(), ClientError> {
        let program = std::env::current_exe()
            .ok()
            .map(|path| path.with_file_name("rend"))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| PathBuf::from("rend"));
        match expect_reply!(self.call(Request::Status).await, Status) {
            Ok(status) => match judge(&status, revision_time(), || revision_of(&program)) {
                Running::Current => return Ok(()),
                Running::Stale => {
                    self.shutdown().await?;
                    eprintln!("restarting Ren in the background, left by an older build of ren");
                }
                Running::Busy => {
                    eprintln!(
                        "Ren in the background is an older build with {} unfinished tasks; `ren shutdown` replaces it",
                        status.unfinished
                    );
                    return Ok(());
                }
                Running::Mismatched => {
                    eprintln!("rend is an older build than ren; install both from the same source");
                    return Ok(());
                }
            },
            Err(ClientError::NotRunning) => {}
            Err(ClientError::Protocol(ProtocolError::Version { received }))
                if received < PROTOCOL_VERSION =>
            {
                self.shutdown().await?;
                // stderr, so machine output on stdout stays clean.
                eprintln!("restarting Ren in the background, left by an older version of ren");
            }
            Err(error) => return Err(error),
        }
        // Checked here so the reason reaches the user; the daemon could only log it.
        self.directory.ensure()?;
        let first = !self.directory.database_path().exists();
        let mut command = Command::new(program);
        command
            .arg("--data-dir")
            .arg(std::path::absolute(self.directory.path())?)
            .arg("--log-file")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own process group, so Ctrl+C in this terminal does not reach it.
            .process_group(0);
        if let Some(config) = &self.config {
            command.arg("--config").arg(std::path::absolute(config)?);
        }
        let log = self.directory.log_path();
        let earlier = std::fs::metadata(&log).map_or(0, |m| m.len());
        let mut child = command.spawn()?;
        let started = Instant::now();
        let mut exited = None;
        while started.elapsed() < START_TIMEOUT
            || (exited.is_none() && started.elapsed() < CHECK_TIMEOUT)
        {
            if self.connect().await.is_ok() {
                if first {
                    eprintln!(
                        "started rend, a small background program that does the work; `ren shutdown` stops it"
                    );
                }
                return Ok(());
            }
            // An early exit may mean another client's daemon won; give it a moment to listen.
            if exited.is_none() && child.try_wait()?.is_some() {
                exited = Some(Instant::now());
            }
            if exited.is_some_and(|at| at.elapsed() > Duration::from_secs(2)) {
                break;
            }
            sleep(Duration::from_millis(25)).await;
        }
        if let Some(damage) = backup::damage(&self.directory.database_path()) {
            return Err(ClientError::Damaged(Box::new(damage)));
        }
        let said = std::fs::read(&log).unwrap_or_default();
        let new = usize::try_from(earlier).ok().and_then(|at| said.get(at..));
        Err(ClientError::Start {
            reason: reason(&String::from_utf8_lossy(new.unwrap_or_default())),
            log,
        })
    }

    pub(crate) fn restore(&self, damage: &Damage) -> Result<Option<Restored>, ClientError> {
        let lock = self.directory.clone().lock()?;
        backup::restore(&lock, damage).map_err(|error| {
            ClientError::Refused(ErrorBody {
                kind: protocol::ErrorKind::Storage,
                message: error.to_string(),
            })
        })
    }

    async fn open(&self, id: RequestId, request: Request) -> Result<Connection, ClientError> {
        let mut stream = self.connect().await?;
        let frame = encode(&RequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: id,
            request,
        })?;
        timeout(CALL_TIMEOUT, stream.write_all(&frame))
            .await
            .map_err(|_| ClientError::Timeout)??;
        Ok(Connection {
            reader: BufReader::new(stream),
            request_id: id,
        })
    }

    pub(crate) async fn call(&self, request: Request) -> Result<Response, ClientError> {
        self.call_as(new_request_id(), request).await
    }

    /// Repeating a call with the same id is safe for submission and agent creation.
    pub(crate) async fn call_as(
        &self,
        id: RequestId,
        request: Request,
    ) -> Result<Response, ClientError> {
        let limit = match request {
            // A refresh asks the registry about each listed model.
            Request::Probe { .. }
            | Request::Models { .. }
            | Request::Discover { refresh: true } => PROBE_TIMEOUT,
            Request::Status => Duration::from_secs(3),
            Request::DeleteTask { .. } | Request::Forget { .. } => ERASE_TIMEOUT,
            _ => CALL_TIMEOUT,
        };
        let waits = matches!(request, Request::Watch { .. });
        let mut connection = self.open(id, request).await?;
        if waits {
            return connection.receive().await;
        }
        timeout(limit, connection.receive())
            .await
            .map_err(|_| ClientError::Timeout)?
    }

    /// Stops the daemon and waits until it is gone. `None` if it was not running.
    pub(crate) async fn shutdown(&self) -> Result<Option<u32>, ClientError> {
        let unfinished = match expect_reply!(self.call(Request::Shutdown).await, Stopping) {
            Err(ClientError::NotRunning) => return Ok(None),
            // A daemon left running by an older build. A newer one is never stopped.
            Err(ClientError::Protocol(ProtocolError::Version { received }))
                if received < PROTOCOL_VERSION =>
            {
                self.stop_older(received).await?
            }
            other => other?,
        };
        let deadline = Instant::now() + START_TIMEOUT;
        // The lock is free only once the process has let go of its data.
        while self.directory.clone().lock().is_err() {
            if Instant::now() > deadline {
                return Err(ClientError::Timeout);
            }
            sleep(Duration::from_millis(25)).await;
        }
        Ok(Some(unfinished))
    }

    /// `Shutdown` and its reply have the same shape in every version that has them.
    async fn stop_older(&self, version: u32) -> Result<u32, ClientError> {
        let mut stream = self.connect().await?;
        let frame = encode(&RequestEnvelope {
            version,
            request_id: new_request_id(),
            request: Request::Shutdown,
        })?;
        let mut reply = String::new();
        timeout(CALL_TIMEOUT, async {
            stream.write_all(&frame).await?;
            BufReader::new(stream)
                .take(MAX_FRAME_BYTES as u64)
                .read_line(&mut reply)
                .await
        })
        .await
        .map_err(|_| ClientError::Timeout)??;
        serde_json::from_str::<serde_json::Value>(&reply)
            .ok()
            .and_then(|reply| reply["outcome"]["ok"]["value"].as_u64())
            .and_then(|unfinished| u32::try_from(unfinished).ok())
            .ok_or(ClientError::Protocol(ProtocolError::Version {
                received: version,
            }))
    }

    /// A download in progress; dropping the connection cancels it.
    pub(crate) async fn pull(&self, model: String) -> Result<Connection, ClientError> {
        self.open(new_request_id(), Request::Pull { model }).await
    }

    pub(crate) async fn sign_in(&self) -> Result<Connection, ClientError> {
        self.open(new_request_id(), Request::SignIn).await
    }

    pub(crate) async fn bypass(
        &self,
        workspace: WorkspaceId,
        agent: AgentName,
    ) -> Result<(), ClientError> {
        let request = Request::Bypass { workspace, agent };
        let mut held = self.open(new_request_id(), request).await?;
        held.receive().await?;
        match held.receive().await {
            Err(ClientError::Io(_)) => Ok(()),
            Err(error) => Err(error),
            Ok(_) => Err(ClientError::Unexpected),
        }
    }

    pub(crate) async fn follow(&self, run: RunId) -> Result<Connection, ClientError> {
        self.open(new_request_id(), Request::Follow { run }).await
    }
}

impl Connection {
    async fn receive(&mut self) -> Result<Response, ClientError> {
        let mut parts = String::new();
        loop {
            let reply = self.frame().await?;
            let response = match reply.outcome {
                Outcome::Error(error) => return Err(ClientError::Refused(error)),
                Outcome::Ok(response) => response,
                Outcome::Part { text, last } => {
                    parts.push_str(&text);
                    if parts.len() > MAX_REPLY_BYTES {
                        return Err(ClientError::Protocol(ProtocolError::TooLarge));
                    }
                    if !last {
                        continue;
                    }
                    serde_json::from_str(&parts).map_err(ProtocolError::from)?
                }
            };
            return match reply.request_id == Some(self.request_id) {
                true => Ok(response),
                false => Err(ClientError::Unexpected),
            };
        }
    }

    async fn frame(&mut self) -> Result<ResponseEnvelope, ClientError> {
        let mut frame = Vec::new();
        (&mut self.reader)
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_until(b'\n', &mut frame)
            .await?;
        if frame.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Ren in the background closed the connection; saved work is kept",
            )
            .into());
        }
        Ok(decode_response(&frame)?)
    }

    /// The next download progress, or `None` once it is complete.
    pub(crate) async fn next_progress(&mut self) -> Result<Option<PullProgress>, ClientError> {
        match self.receive().await? {
            Response::Pulling(progress) => Ok(Some(progress)),
            Response::Done => Ok(None),
            _ => Err(ClientError::Unexpected),
        }
    }

    pub(crate) async fn next_sign_in(&mut self) -> Result<Result<PlanView, String>, ClientError> {
        match self.receive().await? {
            Response::SigningIn { address } => Ok(Err(address)),
            Response::Plan(plan) => Ok(Ok(plan)),
            _ => Err(ClientError::Unexpected),
        }
    }

    /// The next update of a followed run. There is no deadline: models may be slow.
    pub(crate) async fn next_update(&mut self) -> Result<Update, ClientError> {
        match self.receive().await? {
            Response::Update(update) => Ok(update),
            _ => Err(ClientError::Unexpected),
        }
    }
}

/// Extracts the expected response variant.
macro_rules! expect_reply {
    ($response:expr, $variant:ident) => {
        match $response {
            Ok(protocol::Response::$variant(value)) => Ok(value),
            Ok(_) => Err($crate::client::ClientError::Unexpected),
            Err(error) => Err(error),
        }
    };
}
pub(crate) use expect_reply;

#[derive(Debug, PartialEq)]
enum Running {
    Current,
    Stale,
    Busy,
    Mismatched,
}

fn judge(status: &DaemonStatus, mine: u64, installed: impl FnOnce() -> String) -> Running {
    if status.revision_time >= mine {
        Running::Current
    } else if installed() == status.revision {
        Running::Mismatched
    } else if status.unfinished > 0 {
        Running::Busy
    } else {
        Running::Stale
    }
}

fn revision_of(program: &Path) -> String {
    Command::new(program)
        .arg("--version")
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .and_then(|text| Some(text.split_once('(')?.1.split_once(')')?.0.to_owned()))
        .unwrap_or_default()
}

fn reason(log: &str) -> String {
    log.lines()
        .rev()
        .find_map(|line| line.split_once("error="))
        .map_or_else(String::new, |(_, error)| format!(": {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Answers as a daemon speaking `version`, returning the versions it was asked in.
    async fn daemon(listener: UnixListener, version: u32, requests: usize) -> io::Result<Vec<u64>> {
        let mut asked = Vec::new();
        for _ in 0..requests {
            let (stream, _) = listener.accept().await?;
            let mut stream = BufReader::new(stream);
            let mut line = String::new();
            stream.read_line(&mut line).await?;
            let request: serde_json::Value = serde_json::from_str(&line)?;
            let sent = request["version"].as_u64().unwrap_or(0);
            asked.push(sent);
            let outcome = if sent == u64::from(version) {
                r#"{"ok":{"type":"stopping","value":2}}"#
            } else {
                r#"{"error":{"kind":"protocol","message":"unsupported"}}"#
            };
            let reply = format!(r#"{{"version":{version},"request_id":null,"outcome":{outcome}}}"#);
            stream.write_all(format!("{reply}\n").as_bytes()).await?;
        }
        Ok(asked)
    }

    #[test]
    fn a_daemon_is_replaced_only_when_idle_and_a_restart_would_change_it() {
        let status = |revision_time, unfinished| DaemonStatus {
            daemon_version: "0.1.0".to_owned(),
            revision: "old".to_owned(),
            revision_time,
            unfinished,
            pid: 1,
            schema_version: 1,
        };
        let new = || "new".to_owned();
        assert_eq!(judge(&status(2, 0), 2, new), Running::Current);
        assert_eq!(judge(&status(3, 0), 2, new), Running::Current);
        assert_eq!(judge(&status(1, 0), 2, new), Running::Stale);
        assert_eq!(judge(&status(1, 4), 2, new), Running::Busy);
        assert_eq!(
            judge(&status(1, 0), 2, || "old".to_owned()),
            Running::Mismatched
        );
    }

    #[tokio::test]
    async fn an_older_daemon_is_stopped_and_a_newer_one_is_left_alone() -> TestResult {
        let temporary = tempfile::tempdir()?;
        let directory = DataDir::resolve(Some(temporary.path().join("data")), |_| None)?;
        directory.ensure()?;
        let client = Client::new(directory.clone(), None);

        let older = PROTOCOL_VERSION - 1;
        let server = tokio::spawn(daemon(
            UnixListener::bind(directory.socket_path())?,
            older,
            2,
        ));
        assert_eq!(client.shutdown().await?, Some(2));
        assert_eq!(server.await??, [PROTOCOL_VERSION, older].map(u64::from));

        std::fs::remove_file(directory.socket_path())?;
        let newer = PROTOCOL_VERSION + 1;
        let server = tokio::spawn(daemon(
            UnixListener::bind(directory.socket_path())?,
            newer,
            1,
        ));
        assert!(matches!(
            client.shutdown().await,
            Err(ClientError::Protocol(ProtocolError::Version { .. }))
        ));
        assert_eq!(server.await??, [u64::from(PROTOCOL_VERSION)]);
        Ok(())
    }

    #[test]
    fn a_failed_start_repeats_why_the_daemon_stopped() {
        let log = "INFO rend: starting\nERROR rend: daemon stopped error=schema 99 is newer\n";
        assert_eq!(super::reason(log), ": schema 99 is newer");
        assert_eq!(super::reason("INFO rend: starting\n"), "");
    }
}
