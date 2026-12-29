//! IPC framing: newline-terminated JSON envelopes. A connection carries one request; only `Follow`
//! answers it with more than one response. A response too large for one frame is sent as parts.

use crate::{ErrorBody, Request, RequestId, Response};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

pub const PROTOCOL_VERSION: u32 = 33;
/// Largest accepted frame, including the terminating newline.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;
const PART_BYTES: usize = 384 * 1024;
pub const MAX_REPLY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestEnvelope {
    pub version: u32,
    pub request_id: RequestId,
    pub request: Request,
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
    Part { text: String, last: bool },
    Error(ErrorBody),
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

pub fn encode_reply(reply: ResponseEnvelope) -> Result<Vec<Vec<u8>>, ProtocolError> {
    match encode(&reply) {
        Err(ProtocolError::TooLarge) => {}
        whole => return whole.map(|frame| vec![frame]),
    }
    let ResponseEnvelope {
        version,
        request_id,
        outcome,
    } = reply;
    let Outcome::Ok(response) = outcome else {
        return Err(ProtocolError::TooLarge);
    };
    let text = serde_json::to_string(&response)?;
    if text.len() > MAX_REPLY_BYTES {
        return Err(ProtocolError::TooLarge);
    }
    let mut frames = Vec::new();
    let mut from = 0;
    while from < text.len() {
        let mut to = text.len().min(from + PART_BYTES);
        while !text.is_char_boundary(to) {
            to -= 1;
        }
        let part = Outcome::Part {
            text: text[from..to].to_owned(),
            last: to == text.len(),
        };
        frames.push(encode(&ResponseEnvelope {
            version,
            request_id,
            outcome: part,
        })?);
        from = to;
    }
    Ok(frames)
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
        let frame = b"{\"version\":99,\"shape\":\"unknown\"}\n";
        assert!(matches!(
            decode_request(frame),
            Err(ProtocolError::Version { received: 99 })
        ));
    }

    #[test]
    fn truncated_oversized_and_garbage_frames_are_rejected() {
        assert!(matches!(
            decode_request(b"{\"version\":2"),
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

    #[test]
    fn a_reply_larger_than_a_frame_arrives_in_parts() -> Result<(), Box<dyn std::error::Error>> {
        let reply = ResponseEnvelope {
            version: PROTOCOL_VERSION,
            request_id: None,
            outcome: Outcome::Ok(Response::SigningIn {
                address: "\"é\n".repeat(MAX_FRAME_BYTES),
            }),
        };
        let frames = encode_reply(reply.clone())?;
        assert!(frames.len() > 1);
        let mut text = String::new();
        for frame in &frames {
            let Outcome::Part { text: part, last } = decode_response(frame)?.outcome else {
                return Err("not a part".into());
            };
            text.push_str(&part);
            assert_eq!(last, Some(frame) == frames.last());
        }
        let Outcome::Ok(sent) = reply.outcome else {
            return Err("not a response".into());
        };
        assert_eq!(serde_json::from_str::<Response>(&text)?, sent);
        Ok(())
    }
}
