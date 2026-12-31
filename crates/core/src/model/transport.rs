//! The HTTP exchange every provider shares: bounded reading, line streaming and typed failures.

use super::ModelError;
use crate::secret::{Secret, redact};
use protocol::Endpoint;
use reqwest::{RequestBuilder, StatusCode, header};
use std::time::Duration;

pub const KEY_REJECTED: &str = "the provider rejected the API key";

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
    let named = |name| response.headers().get(name).and_then(|v| v.to_str().ok());
    let retry_after =
        named(header::RETRY_AFTER).and_then(|asked| wait_asked(asked, named(header::DATE)));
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
            if opens_web_page(&whole) {
                return Err(web_page());
            }
            pending.extend_from_slice(&chunk);
            while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
                let complete: Vec<u8> = pending.drain(..=end).collect();
                if complete.starts_with(b"<") {
                    return Err(web_page());
                }
                line(&String::from_utf8_lossy(&complete))?;
            }
        }
    }
    if !status.is_success() {
        let body = String::from_utf8_lossy(&whole);
        let body = redact(&body, key.map(Secret::expose));
        return Err(classify(status, &body, retry_after));
    }
    Ok(whole)
}

fn wait_asked(asked: &str, sent: Option<&str>) -> Option<Duration> {
    if let Ok(seconds) = asked.trim().parse() {
        return Some(Duration::from_secs(seconds));
    }
    let until = http_date(asked)?;
    let now = sent.and_then(http_date).or_else(|| {
        let now = std::time::UNIX_EPOCH.elapsed().ok()?;
        Some(now.as_secs())
    })?;
    Some(Duration::from_secs(until.saturating_sub(now)))
}

fn http_date(text: &str) -> Option<u64> {
    const MONTHS: &str = "janfebmaraprmayjunjulaugsepoctnovdec";
    let mut month = None;
    let mut clock = None;
    let mut numbers = Vec::new();
    for word in text
        .split([' ', ',', '-'])
        .skip(1)
        .filter(|word| !word.is_empty())
    {
        if let Some((hour, rest)) = word.split_once(':') {
            let (minute, second) = rest.split_once(':')?;
            let part = |text: &str, below: u64| text.parse::<u64>().ok().filter(|n| *n < below);
            clock = Some(part(hour, 24)? * 3600 + part(minute, 60)? * 60 + part(second, 61)?);
        } else if let Ok(number) = word.parse::<u64>() {
            numbers.push(number);
        } else if word.len() == 3 && month.is_none() {
            let at = MONTHS.find(&word.to_ascii_lowercase())?;
            month = (at % 3 == 0).then_some(at as u64 / 3 + 1);
        }
    }
    let (&[day, year], month) = (numbers.as_slice(), month?) else {
        return None;
    };
    let year = match year {
        0..70 => year + 2000,
        70..100 => year + 1900,
        1970..10_000 => year,
        _ => return None,
    };
    if !(1..=31).contains(&day) {
        return None;
    }
    let shifted = if month > 2 { year } else { year - 1 };
    let from_march = (month + 9) % 12;
    let days = 365 * shifted + shifted / 4 - shifted / 100
        + shifted / 400
        + (153 * from_march + 2) / 5
        + day
        - 1;
    (days.checked_sub(719_468)? * 86_400).checked_add(clock?)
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
    let shown: String = said(body).chars().take(ERROR_CHARS).collect();
    let terminal = |hint: &str| ModelError::Terminal(format!("{hint} (HTTP {status}: {shown})"));

    if let Some(refused) = plan_refusal(&lower, &shown) {
        return refused;
    }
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
        return ModelError::ContextOverflow(shown);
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
        StatusCode::UNAUTHORIZED => {
            terminal(&format!("{KEY_REJECTED}; open /model to set it again"))
        }
        StatusCode::FORBIDDEN => terminal(
            "this key is not allowed to use this model; check the account or pick another with /model",
        ),
        StatusCode::NOT_FOUND => terminal("model or endpoint not found; pick another with /model"),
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
            message: format!("model server error (HTTP {status}: {shown})"),
            retry_after,
        },
        _ => terminal("the server rejected the request"),
    }
}

fn plan_refusal(lower: &str, shown: &str) -> Option<ModelError> {
    let (_, code) = lower.split_once("subscription_sharing_")?;
    let is = |name: &str| code.starts_with(name);
    if is("usage_unavailable") || is("user_unavailable") {
        return Some(ModelError::transient(
            "your ChatGPT plan cannot be used right now",
        ));
    }
    let message = if is("usage_limit_exceeded") {
        "your ChatGPT plan has reached its usage limit; see https://chatgpt.com/settings/usage, \
         or pick another model with /model"
            .to_owned()
    } else if is("user_not_eligible") {
        "this ChatGPT account cannot use its plan in other apps; pick another model with /model"
            .to_owned()
    } else if is("invalid_user") {
        "ChatGPT no longer accepts this sign-in; open /model, sign out and sign in again".to_owned()
    } else {
        format!("your ChatGPT plan does not allow this request: {shown}")
    };
    Some(ModelError::Terminal(message))
}

fn web_page() -> ModelError {
    ModelError::Interrupted("the model server sent a web page".to_owned())
}

fn opens_web_page(bytes: &[u8]) -> bool {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    body.trim_ascii_start().starts_with(b"<")
}

fn said(body: &str) -> String {
    let parsed: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
    let parsed = parsed.get(0).unwrap_or(&parsed);
    let message = [
        &parsed["error"]["message"],
        &parsed["message"],
        &parsed["error"],
        &parsed["detail"],
    ]
    .into_iter()
    .find_map(serde_json::Value::as_str);
    match message {
        Some(message) => message.to_owned(),
        None if opens_web_page(body.as_bytes()) => "it sent a web page".to_owned(),
        None => body.to_owned(),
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

    #[tokio::test]
    async fn a_web_page_sent_instead_of_a_stream_is_called_one()
    -> Result<(), Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
        let url = format!("http://{}/v1", listener.local_addr()?);
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = stream.read(&mut [0; 4096]);
                let page = "<!DOCTYPE html>\n<html>sign in to the network</html>\n";
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                );
            }
        });
        let endpoint = Endpoint::try_from(url.clone())?;
        let call = reqwest::Client::new().get(url);
        let said = exchange(call, &endpoint, None, |_| Ok(())).await;
        let said = said
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert!(said.contains("web page"), "{said}");
        Ok(())
    }

    #[tokio::test]
    async fn a_web_page_is_caught_however_it_is_laid_out() -> Result<(), Box<dyn std::error::Error>>
    {
        use std::io::{Read, Write};
        for page in [
            "<!DOCTYPE html><html>sign in to the network</html>",
            "  \n\t<!DOCTYPE html>\n<html>sign in to the network</html>\n",
            "\u{feff}<!DOCTYPE html>\n<html>sign in to the network</html>\n",
            "\u{feff}  <html>sign in to the network</html>",
        ] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            let url = format!("http://{}/v1", listener.local_addr()?);
            let served = page.to_owned();
            std::thread::spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let _ = stream.read(&mut [0; 4096]);
                    let _ = write!(
                        stream,
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{served}",
                        served.len()
                    );
                }
            });
            let endpoint = Endpoint::try_from(url.clone())?;
            let call = reqwest::Client::new().get(url);
            let said = exchange(call, &endpoint, None, |_| Ok(()))
                .await
                .err()
                .map(|error| error.to_string())
                .unwrap_or_default();
            assert!(said.contains("web page"), "{page:?}: {said}");
        }
        for page in ["\u{feff}  <html>502</html>", "\n\n  <html>502</html>"] {
            let shown = classify(StatusCode::BAD_GATEWAY, page, None).to_string();
            assert!(shown.ends_with("it sent a web page)"), "{page:?}: {shown}");
        }
        Ok(())
    }

    #[test]
    fn a_wait_is_read_as_seconds_or_any_http_date_by_the_servers_own_clock() {
        for date in [
            "Sun, 06 Nov 1994 08:49:37 GMT",
            "Sunday, 06-Nov-94 08:49:37 GMT",
            "Sun Nov  6 08:49:37 1994",
        ] {
            assert_eq!(http_date(date), Some(784_111_777), "{date}");
        }
        assert_eq!(
            http_date("Thu, 29 Feb 2024 00:00:00 GMT"),
            Some(1_709_164_800)
        );
        assert_eq!(http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        let sent = Some("Sun, 06 Nov 1994 08:49:07 GMT");
        let asked = |text| wait_asked(text, sent).map(|wait| wait.as_secs());
        assert_eq!(asked("Sun, 06 Nov 1994 08:49:37 GMT"), Some(30));
        assert_eq!(asked("Sun, 06 Nov 1994 08:00:00 GMT"), Some(0));
        assert_eq!(asked(" 120 "), Some(120));
        for wrong in [
            "",
            "soon",
            "-5",
            "1.5",
            "99999999999999999999999",
            "Sun, 06 Nov 1994 25:00:00 GMT",
            "Sun, 41 Nov 1994 08:49:37 GMT",
            "Sun, 06 Foo 1994 08:49:37 GMT",
            "Sun, 06 Nov 99999999999999 08:49:37 GMT",
        ] {
            assert_eq!(asked(wrong), None, "{wrong}");
        }
        assert!(wait_asked("Sun, 06 Nov 1994 08:49:37 GMT", None).is_some());
    }

    #[test]
    fn a_refusal_is_shown_as_its_message_not_as_raw_json() {
        for body in [
            r#"{"error":{"message":"the key is wrong","type":"x"}}"#,
            r#"[{"error":{"message":"the key is wrong"}}]"#,
            r#"{"error":"the key is wrong"}"#,
            r#"{"detail":"the key is wrong"}"#,
        ] {
            let shown = classify(StatusCode::UNAUTHORIZED, body, None).to_string();
            assert!(
                shown.ends_with("(HTTP 401 Unauthorized: the key is wrong)"),
                "{shown}"
            );
        }
        let missing = classify(StatusCode::NOT_FOUND, "{}", None).to_string();
        assert!(missing.contains("pick another with /model"), "{missing}");
        assert!(!missing.contains("ren settings"), "{missing}");
        let page = classify(StatusCode::BAD_GATEWAY, "<html>502</html>", None).to_string();
        assert!(page.ends_with("it sent a web page)"), "{page}");
        let long = "x".repeat(2 * ERROR_CHARS);
        let kept = classify(StatusCode::BAD_REQUEST, &long, None).to_string();
        assert!(kept.len() < ERROR_CHARS + 100, "{}", kept.len());
    }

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
        let refused = kind(StatusCode::FORBIDDEN, "no access to this model").to_string();
        assert!(
            refused.contains("not allowed to use this model"),
            "{refused}"
        );
    }
}
