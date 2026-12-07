//! The typed daemon client shared by commands and the terminal UI.

use protocol::{
    ErrorBody, ErrorCategory, MAX_FRAME_BYTES, Outcome, PROTOCOL_VERSION, ProtocolError,
    PullProgress, Request, RequestEnvelope, RequestId, Response, RunId, Update, decode_response,
    encode,
};
use runtime::{
    id::{IdSource, SystemIds},
    paths::{DataDir, PathError},
};
use std::{
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::UnixStream,
    time::{Instant, sleep, timeout},
};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);
/// Verification may load a large model.
const PROBE_TIMEOUT: Duration = Duration::from_secs(420);
const START_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    #[error("the daemon is not running")]
    NotRunning,
    #[error("cannot talk to the daemon: {0}")]
    Io(#[from] io::Error),
    #[error("the daemon did not answer in time")]
    Timeout,
    #[error("{0}; if ren was upgraded, stop the old rend (see `ren doctor`) and retry")]
    Protocol(#[from] ProtocolError),
    #[error("{}", .0.message)]
    Refused(ErrorBody),
    #[error("the daemon sent an unexpected response")]
    Unexpected,
    #[error("rend did not start; see {log}")]
    Start { log: PathBuf },
    #[error(transparent)]
    Path(#[from] PathError),
}

impl ClientError {
    pub(crate) fn category(&self) -> ErrorCategory {
        match self {
            Self::Refused(body) => body.kind.category(),
            Self::Protocol(_) | Self::Unexpected => ErrorCategory::Protocol,
            Self::Path(_) => ErrorCategory::Config,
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

    /// Starts `rend` in the background unless it is already listening.
    pub(crate) async fn ensure_daemon(&self) -> Result<(), ClientError> {
        match self.connect().await {
            Ok(_) => return Ok(()),
            Err(ClientError::NotRunning) => {}
            Err(error) => return Err(error),
        }
        // Checked here so the reason reaches the user; the daemon could only log it.
        self.directory.ensure()?;
        let program = std::env::current_exe()
            .ok()
            .map(|path| path.with_file_name("rend"))
            .filter(|path| path.is_file())
            .unwrap_or_else(|| PathBuf::from("rend"));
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
        let mut child = command.spawn()?;
        let deadline = Instant::now() + START_TIMEOUT;
        let mut exited = None;
        while Instant::now() < deadline {
            if self.connect().await.is_ok() {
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
        Err(ClientError::Start {
            log: self.directory.log_path(),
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

    /// A download in progress; dropping the connection cancels it.
    pub(crate) async fn pull(&self, model: String) -> Result<Connection, ClientError> {
        self.open(new_request_id(), Request::Pull { model }).await
    }

    pub(crate) async fn follow(&self, run: RunId) -> Result<Connection, ClientError> {
        self.open(new_request_id(), Request::Follow { run }).await
    }
}

impl Connection {
    async fn receive(&mut self) -> Result<Response, ClientError> {
        let mut frame = Vec::new();
        (&mut self.reader)
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_until(b'\n', &mut frame)
            .await?;
        if frame.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "the daemon closed the connection; saved work is kept",
            )
            .into());
        }
        let reply = decode_response(&frame)?;
        match reply.outcome {
            Outcome::Error(error) => Err(ClientError::Refused(error)),
            Outcome::Ok(response) if reply.request_id == Some(self.request_id) => Ok(response),
            Outcome::Ok(_) => Err(ClientError::Unexpected),
        }
    }

    /// The next download progress, or `None` once it is complete.
    pub(crate) async fn next_progress(&mut self) -> Result<Option<PullProgress>, ClientError> {
        match self.receive().await? {
            Response::Pulling(progress) => Ok(Some(progress)),
            Response::Done => Ok(None),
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
