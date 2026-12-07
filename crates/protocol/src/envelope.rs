//! IPC framing: one newline-terminated JSON envelope per message, one exchange per connection.

use crate::{ErrorCategory, RequestId};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const PROTOCOL_VERSION: u32 = 1;
/// Largest accepted frame, including the terminating newline.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub version: u32,
    pub request_id: RequestId,
    pub request: Request,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    Status,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResponseEnvelope {
    pub version: u32,
    /// Absent when the request was too malformed to identify.
    pub request_id: Option<RequestId>,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok(Response),
    Error(ErrorBody),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    Status(DaemonStatus),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub daemon_version: String,
    pub pid: u32,
    pub schema_version: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub category: ErrorCategory,
    pub message: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    #[error("frame exceeds {MAX_FRAME_BYTES} bytes")]
    TooLarge,
    #[error("connection closed before a complete frame arrived")]
    Incomplete,
    #[error("malformed message: {0}")]
    Malformed(#[from] serde_json::Error),
    #[error("protocol version {received} is not supported (this build speaks {PROTOCOL_VERSION})")]
    Version { received: u32 },
}

/// Serializes a message into a newline-terminated frame.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, ProtocolError> {
    let mut frame = serde_json::to_vec(message)?;
    frame.push(b'\n');
    if frame.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    Ok(frame)
}

pub fn decode_request(frame: &[u8]) -> Result<RequestEnvelope, ProtocolError> {
    decode(frame)
}

pub fn decode_response(frame: &[u8]) -> Result<ResponseEnvelope, ProtocolError> {
    decode(frame)
}

fn decode<T: DeserializeOwned>(frame: &[u8]) -> Result<T, ProtocolError> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
    }

    if frame.len() > MAX_FRAME_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    let body = frame.strip_suffix(b"\n").ok_or(ProtocolError::Incomplete)?;
    // Version first, so a newer body reports incompatibility instead of "malformed".
    let Header { version } = serde_json::from_slice(body)?;
    if version != PROTOCOL_VERSION {
        return Err(ProtocolError::Version { received: version });
    }
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> Result<RequestEnvelope, uuid::Error> {
        Ok(RequestEnvelope {
            version: PROTOCOL_VERSION,
            request_id: "00000000-0000-0000-0000-000000000001".parse()?,
            request: Request::Status,
        })
    }

    #[test]
    fn request_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let sent = request()?;
        assert_eq!(decode_request(&encode(&sent)?)?, sent);
        Ok(())
    }

    #[test]
    fn newer_version_is_reported_even_with_an_unknown_body() {
        let frame = b"{\"version\":2,\"shape\":\"unknown\"}\n";
        assert!(matches!(
            decode_request(frame),
            Err(ProtocolError::Version { received: 2 })
        ));
    }

    #[test]
    fn truncated_oversized_and_garbage_frames_are_rejected() {
        assert!(matches!(
            decode_request(b"{\"version\":1"),
            Err(ProtocolError::Incomplete)
        ));
        assert!(matches!(
            decode_request(&vec![b'x'; MAX_FRAME_BYTES + 1]),
            Err(ProtocolError::TooLarge)
        ));
        assert!(matches!(
            decode_request(b"nonsense\n"),
            Err(ProtocolError::Malformed(_))
        ));
        assert!(matches!(
            encode(&"x".repeat(MAX_FRAME_BYTES)),
            Err(ProtocolError::TooLarge)
        ));
    }
}
