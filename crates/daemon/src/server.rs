//! Local IPC over an owner-only Unix socket.

use crate::DaemonError;
use protocol::{
    DaemonStatus, ErrorBody, ErrorKind, MAX_FRAME_BYTES, Outcome, PROTOCOL_VERSION, ProtocolError,
    Request, RequestId, Response, ResponseEnvelope, decode_request, encode_reply,
};
use runtime::{agent::Runtime, paths::DataDirLock};
use rustix::fs::inotify;
use std::{
    fs,
    io::{self, Read},
    os::unix::{
        fs::{FileTypeExt, PermissionsExt},
        net::UnixListener as StdListener,
    },
    path::PathBuf,
    sync::Arc,
    thread,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream, unix::OwnedWriteHalf},
    signal::unix::{SignalKind, signal},
    sync::{Notify, Semaphore},
    task::JoinSet,
    time::{sleep, timeout},
};

const MAX_CONNECTIONS: usize = 128;
/// Bounds reading a request and writing each response; the work itself may take longer.
const IO_TIMEOUT: Duration = Duration::from_secs(5);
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

fn watch_lock(lock: PathBuf, stop: Arc<Notify>) -> io::Result<()> {
    let fd = inotify::init(inotify::CreateFlags::CLOEXEC)?;
    let events = inotify::WatchFlags::DELETE
        | inotify::WatchFlags::DELETE_SELF
        | inotify::WatchFlags::MOVED_FROM
        | inotify::WatchFlags::MOVE_SELF;
    inotify::add_watch(&fd, lock.parent().unwrap_or(&lock), events)?;
    let mut events = fs::File::from(fd);
    thread::Builder::new()
        .name("lock-watch".into())
        .spawn(move || {
            let mut buffer = [0_u8; 1024];
            loop {
                match events.read(&mut buffer) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) | Ok(0) => return,
                    Ok(_) if !lock.exists() => return stop.notify_one(),
                    Ok(_) => {}
                }
            }
        })?;
    Ok(())
}

/// Serves requests until SIGINT, SIGTERM or removal of the data directory lock, then stops execution and drains connections.
pub(crate) async fn serve(
    socket: &Socket,
    lock: PathBuf,
    status: DaemonStatus,
    runtime: Runtime,
) -> Result<(), DaemonError> {
    let listener = socket
        .listener
        .try_clone()
        .and_then(UnixListener::from_std)
        .map_err(io_error("listen on the socket"))?;
    let signals = |kind| signal(kind).map_err(io_error("watch for signals"));
    let mut interrupt = signals(SignalKind::interrupt())?;
    let mut terminate = signals(SignalKind::terminate())?;
    // A closing terminal must not stop work, so SIGHUP is received and ignored.
    let _hangup = signals(SignalKind::hangup())?;
    let status = Arc::new(status);
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let mut connections = JoinSet::new();
    let stop = Arc::new(Notify::new());
    watch_lock(lock, Arc::clone(&stop)).map_err(io_error("watch the data directory"))?;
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
            () = stop.notified() => break,
            Some(joined) = connections.join_next() => {
                if let Err(error) = joined {
                    tracing::error!(%error, "connection task failed");
                }
            }
            (slot, accepted) = accept => match (slot, accepted) {
                (Ok(slot), Ok((stream, _))) => {
                    let status = Arc::clone(&status);
                    let runtime = runtime.clone();
                    let stop = Arc::clone(&stop);
                    connections.spawn(async move {
                        let _slot = slot;
                        if let Err(error) = connection(stream, &status, &runtime, &stop).await {
                            tracing::warn!(%error, "connection failed");
                        }
                    });
                }
                (_, Err(error)) => {
                    tracing::warn!(%error, "accept failed");
                    sleep(ACCEPT_RETRY_DELAY).await;
                }
                (Err(error), _) => {
                    return Err(io_error("limit connections")(io::Error::other(error)));
                }
            },
        }
    }

    tracing::info!("shutting down");
    runtime.shutdown().await;
    let drain = async { while connections.join_next().await.is_some() {} };
    if timeout(IO_TIMEOUT, drain).await.is_err() {
        connections.abort_all();
    }
    Ok(())
}

async fn connection(
    stream: UnixStream,
    status: &DaemonStatus,
    runtime: &Runtime,
    stop: &Notify,
) -> Result<(), ExchangeError> {
    let (read, mut write) = stream.into_split();
    let mut reader = BufReader::new(read.take(MAX_FRAME_BYTES as u64 + 1));
    let mut frame = Vec::new();
    timeout(IO_TIMEOUT, reader.read_until(b'\n', &mut frame))
        .await
        .map_err(|_| ExchangeError::Timeout)??;
    if frame.is_empty() {
        return Ok(());
    }
    let envelope = match decode_request(&frame) {
        Ok(envelope) => envelope,
        Err(error) => {
            let body = ErrorBody {
                kind: ErrorKind::Protocol,
                message: error.to_string(),
            };
            return reply(&mut write, None, Outcome::Error(body)).await;
        }
    };
    let id = Some(envelope.request_id);
    let outcome = match envelope.request {
        Request::Status => runtime.unfinished().await.map(|unfinished| {
            Response::Status(DaemonStatus {
                unfinished,
                ..status.clone()
            })
        }),
        Request::Follow { run } => match runtime.follow(run).await {
            Ok(mut follow) => {
                let mut ignored = [0];
                loop {
                    let update = tokio::select! {
                        update = follow.next() => update,
                        // The client sends nothing more; any read result means it left.
                        _ = reader.read(&mut ignored) => return Ok(()),
                    };
                    let Some(update) = update else {
                        return Ok(());
                    };
                    let outcome = Outcome::Ok(Response::Update(update));
                    reply(&mut write, id, outcome).await?;
                }
            }
            Err(error) => Err(error),
        },
        request @ (Request::Pull { .. } | Request::SignIn) => {
            let mut updates = match request {
                Request::Pull { model } => runtime.pull(model),
                _ => runtime.sign_in(),
            };
            let mut ignored = [0];
            loop {
                let update = tokio::select! {
                    update = updates.recv() => update,
                    // Leaving cancels the download.
                    _ = reader.read(&mut ignored) => return Ok(()),
                };
                let Some(update) = update else {
                    return Ok(());
                };
                let finished = !matches!(
                    update,
                    Ok(Response::Pulling(_) | Response::SigningIn { .. })
                );
                let outcome = update.map_or_else(Outcome::Error, Outcome::Ok);
                reply(&mut write, id, outcome).await?;
                if finished {
                    return Ok(());
                }
            }
        }
        Request::Bypass { workspace, agent } => match runtime.bypass(workspace, agent).await {
            Ok(bypassing) => {
                reply(&mut write, id, Outcome::Ok(Response::Done)).await?;
                let mut ignored = [0];
                tokio::select! {
                    () = bypassing.ended() => {}
                    _ = reader.read(&mut ignored) => {}
                }
                if let Err(error) = bypassing.finish().await {
                    tracing::warn!(error = %error.message, "the end of a bypass was not announced");
                }
                return Ok(());
            }
            Err(error) => Err(error),
        },
        // These only read or wait, so they are abandoned when the client leaves.
        request @ (Request::Watch { .. } | Request::Probe { .. } | Request::Discover { .. }) => {
            let mut ignored = [0];
            tokio::select! {
                outcome = runtime.handle(envelope.request_id, request) => outcome,
                _ = reader.read(&mut ignored) => return Ok(()),
            }
        }
        Request::Shutdown => {
            let outcome = runtime.handle(envelope.request_id, Request::Shutdown).await;
            let accepted = outcome.is_ok();
            let sent = reply(
                &mut write,
                id,
                outcome.map_or_else(Outcome::Error, Outcome::Ok),
            )
            .await;
            if accepted {
                stop.notify_one();
            }
            return sent;
        }
        request => runtime.handle(envelope.request_id, request).await,
    };
    let outcome = outcome.map_or_else(Outcome::Error, Outcome::Ok);
    reply(&mut write, id, outcome).await
}

async fn reply(
    write: &mut OwnedWriteHalf,
    request_id: Option<RequestId>,
    outcome: Outcome,
) -> Result<(), ExchangeError> {
    let frames = encode_reply(ResponseEnvelope {
        version: PROTOCOL_VERSION,
        request_id,
        outcome,
    })?;
    for frame in frames {
        timeout(IO_TIMEOUT, write.write_all(&frame))
            .await
            .map_err(|_| ExchangeError::Timeout)??;
    }
    Ok(())
}

#[derive(Debug, thiserror::Error)]
enum ExchangeError {
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("client was too slow")]
    Timeout,
}
