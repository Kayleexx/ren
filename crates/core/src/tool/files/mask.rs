use regex::bytes::{Captures, Regex};
use std::sync::LazyLock;

pub(super) const BEFORE: usize = 16 * 1024;
pub(super) const AFTER: usize = 4 * 1024;
pub(super) const NOTE: &str = "[credentials are shown as *]";

const NOT_A_SECRET_NAME: [&str; 12] = [
    "_URL", "_URI", "_FILE", "_PATH", "_DIR", "_NAME", "_ENV", "_ID", "_LIMIT", "_TTL", "_LENGTH",
    "_HEADER",
];

#[derive(Clone, Copy)]
enum Check {
    Always,
    Random,
    Assigned,
    Plain,
}

fn compiled(rules: &[(&str, Check)]) -> Vec<(Regex, Check)> {
    rules
        .iter()
        .filter_map(|(pattern, check)| Some((Regex::new(pattern).ok()?, *check)))
        .collect()
}

static HINT: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?-u)AKIA|ASIA|ABIA|ACCA|A3T|gh[pousr]_|github_pat_|glpat-|xox|sk-|sk_|rk_|AIza|eyJ|://",
        r"|(?i:key|secret|token|passw|credential)"
    ))
    .ok()
});

static RULES: LazyLock<Vec<(Regex, Check)>> = LazyLock::new(|| {
    compiled(&[
        (
            r"(?-u)\b((?:A3T[A-Z0-9]|AKIA|ASIA|ABIA|ACCA)[A-Z2-7]{16})\b",
            Check::Always,
        ),
        (
            r"(?-u)\b(gh[pousr]_[0-9A-Za-z]{36,}|github_pat_\w{40,})",
            Check::Always,
        ),
        (r"(?-u)\b(glpat-[\w-]{20,})", Check::Always),
        (r"(?-u)\b(xox[abposr]-[0-9A-Za-z-]{10,})", Check::Always),
        (
            r"(?-u)\b((?:sk|rk)_(?:test|live|prod)_[0-9A-Za-z]{10,})",
            Check::Always,
        ),
        (r"(?-u)\b(AIza[\w-]{35})", Check::Always),
        (
            r"(?-u)\b(eyJ[\w-]{10,}\.eyJ[\w/\\-]{10,}\.[\w/\\-]{10,}={0,2})",
            Check::Always,
        ),
        (r"(?-u)\b(sk-[A-Za-z0-9_-]{20,})", Check::Random),
        (
            r#"(?-u)[a-z][a-z0-9+.-]*://[^/\s:@'"]*:([^/\s@'"$<{*]{3,})@"#,
            Check::Always,
        ),
        (
            r#"(?-u)(?m)^[ \t]*(?:export[ \t]+)?(?P<name>[A-Z0-9_]*(?:API_?KEY|SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE_KEY|ACCESS_KEY|CREDENTIALS?)[A-Z0-9_]*)[ \t]*=[ \t]*["']?(?P<value>[^ \t\r\n"'#$<{(\[*][^ \t\r\n"'#]{3,})"#,
            Check::Assigned,
        ),
        (
            r#"(?-u)(?i)(?:api[_-]?key|secret|token|passwd|password|access[_-]?key|auth[_-]?key)\w{0,20}["']?[ \t]*(?::=|=>|:|=)[ \t]*["']([^"'\s$<{*]{10,150})["']"#,
            Check::Random,
        ),
        (
            r#"(?-u)(?m)^[ \t-]*(?i:password|passwd|secret|token|api[_-]?key|client[_-]?secret)[ \t]*:[ \t]+([^\s"'#$<{\[*(.]{6,})[ \t]*\r?$"#,
            Check::Plain,
        ),
    ])
});

static KEY_EDGE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"(?-u)-----(BEGIN|END)[ A-Z0-9_-]{0,100}PRIVATE KEY(?: BLOCK)?-----").ok()
});

fn varied(value: &[u8]) -> bool {
    let mut counts = [0_u32; 256];
    for byte in value {
        counts[usize::from(*byte)] += 1;
    }
    let length = value.len() as f64;
    let entropy: f64 = counts
        .iter()
        .filter(|count| **count > 0)
        .map(|count| {
            let share = f64::from(*count) / length;
            -share * share.log2()
        })
        .sum();
    entropy >= 3.0
}

fn mixed(value: &[u8]) -> bool {
    value.iter().any(u8::is_ascii_digit) && value.iter().any(u8::is_ascii_alphabetic)
}

fn secret(found: &Captures<'_>, check: Check) -> Option<(usize, usize)> {
    let value = found.name("value").or_else(|| found.get(1))?;
    let text = value.as_bytes();
    let secret = match check {
        Check::Always => true,
        Check::Random => mixed(text) && varied(text),
        Check::Plain => mixed(text),
        Check::Assigned => {
            let name = found.name("name").map_or(&b""[..], |name| name.as_bytes());
            !NOT_A_SECRET_NAME
                .iter()
                .any(|end| name.ends_with(end.as_bytes()))
                && !text.iter().all(u8::is_ascii_digit)
                && !text.contains(&b'(')
                && ![&b"true"[..], b"false", b"none", b"null", b"None"].contains(&text)
        }
    };
    secret.then(|| (value.start(), value.end()))
}

/// Where the private key block is open after the last text seen.
#[derive(Default)]
pub(super) struct Masker {
    inside_key: bool,
}

impl Masker {
    /// Follows private key blocks through text that is not itself shown.
    pub(super) fn pass(&mut self, bytes: &[u8]) {
        if let Some(edge) = KEY_EDGE.as_ref()
            && let Some(last) = edge.captures_iter(bytes).last()
        {
            self.inside_key = last.get(1).is_some_and(|word| word.as_bytes() == b"BEGIN");
        }
    }

    /// Overwrites credentials with `*`, keeping every byte position.
    pub(super) fn mask(&mut self, bytes: &mut [u8]) -> bool {
        let mut spans = Vec::new();
        let mut open = self.inside_key.then_some(0);
        if let Some(edge) = KEY_EDGE.as_ref() {
            for found in edge.captures_iter(bytes) {
                let Some(whole) = found.get(0) else { continue };
                if found.get(1).is_some_and(|word| word.as_bytes() == b"BEGIN") {
                    open = Some(whole.end());
                } else {
                    spans.push((open.take().unwrap_or(0), whole.start()));
                }
            }
        }
        self.inside_key = open.is_some();
        if let Some(from) = open {
            spans.push((from, bytes.len()));
        }
        if HINT.as_ref().is_none_or(|hint| hint.is_match(bytes)) {
            for (rule, check) in RULES.iter() {
                spans.extend(
                    rule.captures_iter(bytes)
                        .filter_map(|found| secret(&found, *check)),
                );
            }
        }
        let mut masked = false;
        for (from, to) in spans {
            for byte in &mut bytes[from..to] {
                if !matches!(byte, b'\n' | b'\r') {
                    *byte = b'*';
                    masked = true;
                }
            }
        }
        masked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        let mut bytes = text.as_bytes().to_vec();
        Masker::default().mask(&mut bytes);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn credentials_are_overwritten_in_place_and_ordinary_code_is_left_alone() {
        assert_eq!(RULES.len(), 12, "a rule did not compile");
        for (text, secret) in [
            ("key AKIAIOSFODNN7ABCDEFG end", "AKIAIOSFODNN7ABCDEFG"),
            ("ghp_0123456789abcdefghijABCDEFGHIJ012345", "ghp_0123456789"),
            ("url postgres://app:s3cr3tpw@db/x", "s3cr3tpw"),
            ("DB_PASSWORD=hunter2", "hunter2"),
            ("export API_KEY='abcd-efgh-1234'", "abcd-efgh-1234"),
            (
                r#"{"client_secret": "9fA2kQ7xLm4Zp1Rt"}"#,
                "9fA2kQ7xLm4Zp1Rt",
            ),
            ("password: correct4horse", "correct4horse"),
            (
                "-----BEGIN RSA PRIVATE KEY-----\nMIIEow\nq83vEj\n-----END RSA PRIVATE KEY-----",
                "q83vEj",
            ),
            ("q83vEj\n-----END PRIVATE KEY-----", "q83vEj"),
        ] {
            let masked = shown(text);
            assert_eq!(masked.len(), text.len(), "{text}");
            assert!(!masked.contains(secret), "{masked}");
        }
        for text in [
            "let token = lexer.next_token();",
            "const MAX_TOKENS: usize = 4096;",
            "MAX_TOKENS = 4096",
            "TOKEN_URL=https://example.com/token",
            "API_KEY_ENV=DAHL_API_KEY",
            "password = get_password(user)",
            r#"api_key: "${API_KEY}""#,
            r#"token_name = "authorization""#,
            "class=\"sk-spinner-three-bounce-child\"",
            "see https://example.com/a:b",
        ] {
            assert_eq!(shown(text), text);
        }
    }
}
