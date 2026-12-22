//! The HTTP exchange every provider shares: bounded reading, line streaming and typed failures.

use super::ModelError;
use crate::secret::{Secret, redact};
use protocol::Endpoint;
use reqwest::{RequestBuilder, StatusCode, header};
use std::time::Duration;

/// Bounds a runaway or hostile server.
const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
pub(super) const ERROR_CHARS: usize = 400;

/// Sends `call`, passing each line of a successful reply to `line`, and returns the unread body.
pub(super) async fn exchange(
    call: RequestBuilder,
    endpoint: &Endpoint,
    key: Option<&Secret>,
    mut line: impl FnMut(&str) -> Result<(), ModelError>,
) -> Result<Vec<u8>, ModelError> {
    let mut response = call
        .send()
        .await
        .map_err(|error| match error.is_connect() {
            true => unreachable(&error, endpoint),
            false => ModelError::Interrupted(unreachable(&error, endpoint).to_string()),
        })?;
    let status = response.status();
    let retry_after = response
        .headers()
        .get(header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .map(Duration::from_secs);
    let mut whole = Vec::new();
    let mut pending = Vec::new();
    let cut = |error: reqwest::Error| match status.is_success() {
        true => ModelError::Interrupted(unreachable(&error, endpoint).to_string()),
        false => unreachable(&error, endpoint),
    };
    while let Some(chunk) = response.chunk().await.map_err(cut)? {
        if whole.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(ModelError::Terminal(
                "model response is too large".to_owned(),
            ));
        }
        whole.extend_from_slice(&chunk);
        if status.is_success() {
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let complete: Vec<u8> = pending.drain(..=end).collect();
                line(&String::from_utf8_lossy(&complete))?;
            }
        }
    }
    if !status.is_success() {
        let body: String = String::from_utf8_lossy(&whole)
            .chars()
            .take(ERROR_CHARS)
            .collect();
        let body = redact(&body, key.map(Secret::expose));
        return Err(classify(status, &body, retry_after));
    }
    Ok(whole)
}

fn unreachable(error: &reqwest::Error, endpoint: &Endpoint) -> ModelError {
    let what = if error.is_timeout() {
        "timed out waiting for"
    } else if error.is_connect() {
        "cannot connect to"
    } else {
        "lost the connection to"
    };
    ModelError::transient(format!("{what} the model server at {}", endpoint.url()))
}

/// Sorts a failed request into retryable, overflow, or terminal with a next step.
pub(super) fn classify(
    status: StatusCode,
    body: &str,
    retry_after: Option<Duration>,
) -> ModelError {
    let lower = body.to_lowercase();
    let says = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
    let terminal = |hint: &str| ModelError::Terminal(format!("{hint} (HTTP {status}: {body})"));

    if says(&[
        "out of memory",
        "more system memory",
        "insufficient memory",
        "failed to allocate",
    ]) {
        return terminal("the server lacks memory for this model; choose a smaller one");
    }
    if status == StatusCode::PAYLOAD_TOO_LARGE
        || says(&[
            "context length",
            "context_length",
            "maximum context",
            "context window",
            "prompt is too long",
        ])
    {
        return ModelError::ContextOverflow(body.to_owned());
    }
    if says(&[
        "does not support tools",
        "tools is not supported",
        "tool use is not supported",
    ]) {
        return terminal("this model cannot use tools; pick another or turn tools off");
    }
    // Waiting does not refill an account, so these are never retried.
    if status == StatusCode::PAYMENT_REQUIRED
        || says(&[
            "insufficient_quota",
            "credit balance",
            "insufficient balance",
        ])
    {
        return terminal("the provider account has no credit left for this model");
    }
    match status {
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            terminal("the provider rejected the API key; open /model to set it again")
        }
        StatusCode::NOT_FOUND => terminal(
            "model or endpoint not found; install or load the model, or run `ren settings`",
        ),
        StatusCode::REQUEST_TIMEOUT | StatusCode::TOO_MANY_REQUESTS => ModelError::Transient {
            message: match refusal_code(body) {
                Some(code) => {
                    format!("the model server is busy or rate limited (HTTP {status}, {code})")
                }
                None => format!("the model server is busy or rate limited (HTTP {status})"),
            },
            retry_after,
        },
        status if status.is_server_error() => ModelError::Transient {
            message: format!("model server error (HTTP {status}: {body})"),
            retry_after,
        },
        _ => terminal("the server rejected the request"),
    }
}

fn refusal_code(body: &str) -> Option<&str> {
    let (_, rest) = body.split_once("\"code\":")?;
    let code = rest.trim_start().strip_prefix('"')?.split('"').next()?;
    (!code.is_empty() && code.len() <= 40).then_some(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_are_classified() {
        let kind = |status, body| classify(status, body, None);
        let body = r#"{"error":{"code":"model_concurrency","message":"at capacity"}}"#;
        assert_eq!(
            kind(StatusCode::TOO_MANY_REQUESTS, body).to_string(),
            "the model server is busy or rate limited (HTTP 429 Too Many Requests, model_concurrency)"
        );
        for (status, body) in [
            (StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded"),
            (StatusCode::from_u16(529).unwrap_or_default(), "overloaded"),
        ] {
            assert!(matches!(kind(status, body), ModelError::Transient { .. }));
        }
        for (status, body) in [
            (StatusCode::BAD_REQUEST, "context_length_exceeded"),
            (StatusCode::BAD_REQUEST, "prompt is too long: 9 > 8"),
            (StatusCode::PAYLOAD_TOO_LARGE, ""),
        ] {
            assert!(matches!(kind(status, body), ModelError::ContextOverflow(_)));
        }
        for (status, body) in [
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                "requires more system memory",
            ),
            (StatusCode::NOT_FOUND, "model 'x' not found"),
            (StatusCode::UNAUTHORIZED, ""),
            (StatusCode::PAYMENT_REQUIRED, ""),
            (StatusCode::TOO_MANY_REQUESTS, "insufficient_quota"),
            (StatusCode::BAD_REQUEST, "llama does not support tools"),
        ] {
            assert!(matches!(kind(status, body), ModelError::Terminal(_)));
        }
    }
}
