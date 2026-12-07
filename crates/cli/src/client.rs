//! One bounded request/response exchange with the daemon.

use protocol::{
    DaemonStatus, MAX_FRAME_BYTES, Outcome, PROTOCOL_VERSION, ProtocolError, Request,
    RequestEnvelope, RequestId, Response, decode_response, encode,
};
use runtime::id::{IdSource, SystemIds};
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::net::UnixStream,
    path::Path,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, thiserror::Error)]
pub(crate) enum ClientError {
    #[error("daemon did not respond: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    #[error("daemon rejected the request: {0}")]
    Rejected(String),
    #[error("daemon answered a different request")]
    Mismatched,
}

/// Returns `None` when no daemon is listening.
pub(crate) fn status(socket: &Path) -> Result<Option<DaemonStatus>, ClientError> {
    let mut stream = match UnixStream::connect(socket) {
        Ok(stream) => stream,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) =>
        {
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;

    let request_id = RequestId::new(SystemIds.next_uuid());
    stream.write_all(&encode(&RequestEnvelope {
        version: PROTOCOL_VERSION,
        request_id,
        request: Request::Status,
    })?)?;
    let mut frame = Vec::new();
    BufReader::new(stream.take(MAX_FRAME_BYTES as u64 + 1)).read_until(b'\n', &mut frame)?;

    let reply = decode_response(&frame)?;
    match reply.outcome {
        Outcome::Error(error) => Err(ClientError::Rejected(error.message)),
        Outcome::Ok(Response::Status(status)) if reply.request_id == Some(request_id) => {
            Ok(Some(status))
        }
        Outcome::Ok(_) => Err(ClientError::Mismatched),
    }
}
