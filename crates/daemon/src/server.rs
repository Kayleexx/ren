//! Local IPC over an owner-only Unix socket.

use crate::DaemonError;
use protocol::{
    DaemonStatus, ErrorBody, ErrorCategory, MAX_FRAME_BYTES, Outcome, PROTOCOL_VERSION,
    ProtocolError, Request, Response, ResponseEnvelope, decode_request, encode,
};
use runtime::paths::DataDirLock;
use std::{
    fs, io,
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixListener as StdListener,
    },
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    signal::unix::{SignalKind, signal},
    sync::Semaphore,
    task::JoinSet,
    time::{sleep, timeout},
};

const MAX_CONNECTIONS: usize = 32;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(5);
const ACCEPT_RETRY_DELAY: Duration = Duration::from_millis(100);

fn io_error(action: &'static str) -> impl FnOnce(io::Error) -> DaemonError {
    move |source| DaemonError::Io { action, source }
}

/// The bound socket, removed again on drop.
#[derive(Debug)]
pub(crate) struct Socket {
    listener: StdListener,
    path: PathBuf,
}

impl Socket {
    /// Holding the data directory lock proves any existing socket is left over from a dead daemon.
    pub(crate) fn bind(lock: &DataDirLock) -> Result<Self, DaemonError> {
        let path = lock.directory().socket_path();
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_socket() => {
                fs::remove_file(&path).map_err(io_error("remove the stale socket"))?;
            }
            Ok(_) => {
                return Err(io_error("create the socket")(io::Error::other(
                    "a non-socket file is in the way at rend.sock",
                )));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(io_error("inspect the socket path")(error)),
        }
        let listener = StdListener::bind(&path).map_err(io_error(
            "bind the socket (is the data directory path too long?)",
        ))?;
        let socket = Self { listener, path };
        fs::set_permissions(&socket.path, fs::Permissions::from_mode(0o600))
            .map_err(io_error("restrict socket permissions"))?;
        socket
            .listener
            .set_nonblocking(true)
            .map_err(io_error("configure the socket"))?;
        Ok(socket)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_file(&self.path) {
            tracing::warn!(%error, "could not remove the socket");
        }
    }
}

/// Serves requests until SIGINT or SIGTERM, then drains open connections.
pub(crate) async fn serve(socket: &Socket, status: DaemonStatus) -> Result<(), DaemonError> {
    let listener = socket
        .listener
        .try_clone()
        .and_then(UnixListener::from_std)
        .map_err(io_error("listen on the socket"))?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(io_error("watch for SIGINT"))?;
    let mut terminate = signal(SignalKind::terminate()).map_err(io_error("watch for SIGTERM"))?;
    let status = Arc::new(status);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    tracing::info!(pid = status.pid, "ready");

    loop {
        // A slot is taken before accepting, so excess clients queue in the socket backlog.
        let accept = async {
            let slot = Arc::clone(&slots).acquire_owned().await;
            (slot, listener.accept().await)
        };
        tokio::select! {
            _ = interrupt.recv() => break,
            _ = terminate.recv() => break,
            Some(joined) = connections.join_next() => {
                if let Err(error) = joined {
                    tracing::error!(%error, "connection task failed");
                }
            }
            (slot, accepted) = accept => match (slot, accepted) {
                (Ok(slot), Ok((stream, _))) => {
                    let status = Arc::clone(&status);
                    connections.spawn(async move {
                        let _slot = slot;
                        match timeout(EXCHANGE_TIMEOUT, exchange(stream, &status)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(error)) => tracing::warn!(%error, "connection failed"),
                            Err(_) => tracing::warn!("connection timed out"),
                        }
                    });
                }
                (_, Err(error)) => {
                    tracing::warn!(%error, "accept failed");
                    sleep(ACCEPT_RETRY_DELAY).await;
                }
                (Err(error), _) => return Err(io_error("limit connections")(io::Error::other(error))),
            },
        }
    }

    tracing::info!("shutting down");
    // Every connection is bounded by EXCHANGE_TIMEOUT, so draining terminates.
    while connections.join_next().await.is_some() {}
    Ok(())
}

async fn exchange(stream: UnixStream, status: &DaemonStatus) -> Result<(), ExchangeError> {
    let (read, mut write) = stream.into_split();
    let mut frame = Vec::new();
    BufReader::new(read.take(MAX_FRAME_BYTES as u64 + 1))
        .read_until(b'\n', &mut frame)
        .await?;
    if frame.is_empty() {
        return Ok(());
    }

    let response = match decode_request(&frame) {
        Ok(envelope) => ResponseEnvelope {
            version: PROTOCOL_VERSION,
            request_id: Some(envelope.request_id),
            outcome: Outcome::Ok(match envelope.request {
                Request::Status => Response::Status(status.clone()),
            }),
        },
        Err(error) => ResponseEnvelope {
            version: PROTOCOL_VERSION,
            request_id: None,
            outcome: Outcome::Error(ErrorBody {
                category: ErrorCategory::Protocol,
                message: error.to_string(),
            }),
        },
    };
    write.write_all(&encode(&response)?).await?;
    write.shutdown().await?;
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum ExchangeError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
}
