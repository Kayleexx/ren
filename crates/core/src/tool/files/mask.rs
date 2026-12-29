use super::Sandbox;
use regex::bytes::{Captures, Regex};
use std::sync::LazyLock;

pub(super) const BEFORE: usize = 16 * 1024;
pub(super) const AFTER: usize = 4 * 1024;
pub(crate) const NOTE: &str =
    "[some values that look like credentials are shown as *; others may not be]";

const NOT_A_SECRET_NAME: [&str; 12] = [
    "_URL", "_URI", "_FILE", "_PATH", "_DIR", "_NAME", "_ENV", "_ID", "_LIMIT", "_TTL", "_LENGTH",
    "_HEADER",
];

const ORDINARY: [&str; 21] = [
    "required",
    "optional",
    "undefined",
    "nullable",
    "encrypted",
    "disabled",
    "generated",
    "redacted",
    "incorrect",
    "forgotten",
    "autofill",
    "interactive",
    "environment",
    "external",
    "sensitive",
    "confirmed",
    "unchanged",
    "protected",
    "unlimited",
    "validated",
    "authorization",
];

#[derive(Clone, Copy)]
enum Check {
    Always,
    Random,
    Assigned,
    Plain,
    Loose,
    Mixed,
    Written,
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
        r"|whsec_|(?i:key|secret|token|passw|passphrase|_pass|pwd|credential|bearer|basic)"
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
        (r"(?-u)\b(whsec_[0-9A-Za-z+/=]{16,})", Check::Always),
        (
            r#"(?-u)(?mi)^[ \t]*(?:#+|//+|--|;|\*|<!--)?[\w .-]{0,40}?(?:password|passwd|pwd|passphrase|secret|token|api[ _-]?key|access[ _-]?key|secret[ _-]?key)[ \t]*[:=][ \t]*(?:"([^"\s$<{]{6,})",?|'([^'\s$<{]{6,})',?|([^\s"'$<{\[(*`:][^\s"'<(\[{,;`]{5,}))[ \t]*\r?$"#,
            Check::Written,
        ),
        (
            r#"(?-u)(?i)\b(?:password|passwd|pwd)=([^\s;&"'$<{(*]{6,})"#,
            Check::Mixed,
        ),
        (
            r"(?-u)(?i)<\w*(?:password|passwd|pwd|secret|token|api_?key)>([^<\s${*]{6,})</",
            Check::Written,
        ),
        (
            r#"(?-u)(?i)\b(?:password|passwd|passphrase|token|secret|api key) is:? ["'`]?([^\s"'`*]{5,}[^\s"'`.,;:!?)*])"#,
            Check::Mixed,
        ),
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
            r#"(?-u)(?m)^[ \t]*(?:export[ \t]+)?(?P<name>[A-Z0-9_]*(?:(?:API_?KEY|SECRET|TOKEN|PASSWORD|PASSWD|PRIVATE_KEY|ACCESS_KEY|CREDENTIALS?)[A-Z0-9_]*|_PASS))[ \t]*=[ \t]*["']?(?P<value>[^ \t\r\n"'#$<{(\[*][^ \t\r\n"'#]{3,})"#,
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
        (
            r#"(?-u)(?m)^[ \t]*(?:-[ \t]+)?(?:(?:export|ENV|ARG)[ \t]+)?(?P<name>[\w.-]*(?i:api[_-]?key|secret|token|passw(?:or)?d|access[_-]?key|credential|private[_-]?key)[\w.-]*)[ \t]*[:=][ \t]*(?P<value>[^\s"'#$<{\[*(;,]{6,})[ \t]*\r?$"#,
            Check::Loose,
        ),
        (
            r"(?-u)\b(?i:bearer|basic)[ \t]+([A-Za-z0-9._~+/=-]{16,})",
            Check::Random,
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

fn is_code(value: &[u8]) -> bool {
    value.contains(&b'.')
        && value
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':'))
}

fn ordinary(value: &[u8]) -> bool {
    let value = value.to_ascii_lowercase();
    let names = [&b"password"[..], b"secret", b"token", b"key"];
    ORDINARY.iter().any(|word| value == word.as_bytes())
        || names
            .iter()
            .any(|name| value.windows(name.len()).any(|part| part == *name))
        || value.iter().all(u8::is_ascii_digit)
}

fn describes(name: &[u8]) -> bool {
    let name = name.to_ascii_uppercase();
    NOT_A_SECRET_NAME
        .iter()
        .any(|end| name.ends_with(end.as_bytes()))
}

fn of_a_key(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/' | b'=' | b'\r' | b'\n' | b'\\')
}

/// A marker that is only mentioned in code or prose is not followed by key data.
fn key_follows(rest: &[u8]) -> bool {
    let mut at = 0;
    loop {
        match &rest[at..] {
            [b' ' | b'\t' | b'\r' | b'\n', ..] => at += 1,
            [b'\\', b'n' | b'r', ..] => at += 2,
            _ => break,
        }
    }
    let data = &rest[at..];
    [&b"Proc-Type:"[..], b"Comment:", b"Version:"]
        .iter()
        .any(|header| data.starts_with(header))
        || data
            .iter()
            .take_while(|byte| of_a_key(**byte))
            .filter(|byte| !matches!(byte, b'\r' | b'\n' | b'\\'))
            .count()
            >= 12
}

fn key_blocks(bytes: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut open = None;
    let edges = KEY_EDGE.iter().flat_map(|edge| edge.captures_iter(bytes));
    for found in edges {
        let Some(whole) = found.get(0) else { continue };
        if found.get(1).is_some_and(|word| word.as_bytes() == b"BEGIN") {
            if key_follows(&bytes[whole.end()..]) {
                open = Some(whole.end());
            }
        } else {
            let from = open.take().unwrap_or_else(|| {
                let before = &bytes[..whole.start()];
                before
                    .iter()
                    .rposition(|b| !of_a_key(*b))
                    .map_or(0, |at| at + 1)
            });
            spans.push((from, whole.start()));
        }
    }
    spans.extend(open.map(|from| (from, bytes.len())));
    spans
}

fn secret(found: &Captures<'_>, check: Check) -> Option<(usize, usize)> {
    let value = found
        .name("value")
        .or_else(|| found.iter().skip(1).flatten().next())?;
    let text = value.as_bytes();
    let secret = match check {
        Check::Always => true,
        Check::Random => mixed(text) && varied(text),
        Check::Plain | Check::Mixed => mixed(text),
        Check::Written => !is_code(text) && (mixed(text) || text.len() >= 8 && !ordinary(text)),
        Check::Loose => {
            let name = found.name("name").map_or(&b""[..], |name| name.as_bytes());
            let path = text.iter().any(|b| matches!(b, b'.' | b':'))
                && text
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':'));
            mixed(text) && !path && !describes(name)
        }
        Check::Assigned => {
            let name = found.name("name").map_or(&b""[..], |name| name.as_bytes());
            !describes(name)
                && !text.iter().all(u8::is_ascii_digit)
                && !text.contains(&b'(')
                && ![&b"true"[..], b"false", b"none", b"null", b"None"].contains(&text)
        }
    };
    secret.then(|| (value.start(), value.end()))
}

impl Sandbox {
    pub(crate) fn hides(&self, text: &str) -> bool {
        mask(&mut text.as_bytes().to_vec(), self.known())
    }

    pub(crate) fn shown(&self, text: &str) -> String {
        covered(text, self.known())
    }
}

pub fn holds_key(text: &str) -> bool {
    hidden(text) != text
}

pub(crate) fn hidden(text: &str) -> String {
    covered(text, None)
}

fn covered(text: &str, known: Option<&Regex>) -> String {
    let mut bytes = text.as_bytes().to_vec();
    mask(&mut bytes, known);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Overwrites credentials with `*`, keeping every byte position.
pub(super) fn mask(bytes: &mut [u8], known: Option<&Regex>) -> bool {
    let mut spans = key_blocks(bytes);
    if let Some(known) = known {
        spans.extend(
            known
                .find_iter(bytes)
                .map(|found| (found.start(), found.end())),
        );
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

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(text: &str) -> String {
        let mut bytes = text.as_bytes().to_vec();
        mask(&mut bytes, None);
        String::from_utf8_lossy(&bytes).into_owned()
    }

    #[test]
    fn everyday_ways_of_writing_a_password_are_hidden_too() {
        for (text, secret) in [
            ("# password: CorrectHorseBattery", "CorrectHorseBattery"),
            ("// db password: hunter2secret", "hunter2secret"),
            ("pwd=Tr0ub4dor", "Tr0ub4dor"),
            ("  pwd: swordfishes", "swordfishes"),
            ("<password>opensesame</password>", "opensesame"),
            ("the staging password is Tr0ub4dor.", "Tr0ub4dor"),
            (
                concat!("whsec_", "0123456789abcdefABCDEF0123456789"),
                "whsec_0123",
            ),
            ("password: swordfishes", "swordfishes"),
            ("api_key: abcdefghijkl", "abcdefghijkl"),
            ("db_password: swordfishes", "swordfishes"),
            ("server=db;user=app;pwd=Tr0ub4dor;", "Tr0ub4dor"),
        ] {
            let masked = shown(text);
            assert_eq!(masked.len(), text.len(), "{text}");
            assert!(!masked.contains(secret), "{masked}");
        }
        for text in [
            "password: String,",
            "    password: string;",
            "  password: str",
            "password: required",
            "the password is required",
            "the password is stored hashed",
            "# password: ask the owner",
            "pwd=$(pwd)",
            "token: Token",
            "secret: Secret<String>",
            "<password>${DB_PASSWORD}</password>",
            "api_key: Option<String>",
            "password: config.password",
            "password: optional",
            "Token::CloseCurlyBracket",
            "BYPASS = disabled_for_now",
            "TESTS_PASSED = everything",
        ] {
            assert_eq!(shown(text), text);
        }
    }

    #[test]
    fn credentials_are_overwritten_in_place_and_ordinary_code_is_left_alone() {
        assert_eq!(RULES.len(), 19, "a rule did not compile");
        for (text, secret) in [
            (
                concat!("key AKIA", "IOSFODNN7ABCDEFG end"),
                concat!("AKIA", "IOSFODNN7ABCDEFG"),
            ),
            (
                concat!("ghp_", "0123456789abcdefghijABCDEFGHIJ012345"),
                "ghp_0123456789",
            ),
            ("url postgres://app:s3cr3tpw@db/x", "s3cr3tpw"),
            ("DB_PASSWORD=hunter2", "hunter2"),
            (
                r#"SMTP_PASS = "Tr0ub4dor-fake-smtp""#,
                "Tr0ub4dor-fake-smtp",
            ),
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
            (
                r#"{"k":"-----BEGIN PRIVATE KEY-----\nMIIEvQIBADANBgkqhkiG\n-----END PRIVATE KEY-----"}"#,
                "MIIEvQ",
            ),
            ("  - DB_PASSWORD=hunter2secret", "hunter2secret"),
            ("ENV API_KEY=abc123def456ghi", "abc123def456ghi"),
            ("spring.datasource.password=Sup3rS3cret", "Sup3rS3cret"),
            ("password = Sup3rS3cret99", "Sup3rS3cret99"),
            ("db_password=hunter2secret", "hunter2secret"),
            (
                "AWS_SECRET_ACCESS_KEY: wJalrXUtnFEMI/K7MDENG/bPxRfiCY1",
                "wJalrXUtnFEMI",
            ),
            (
                "Authorization: Bearer 9fA2kQ7xLm4Zp1Rt8",
                "9fA2kQ7xLm4Zp1Rt8",
            ),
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
            "let token = self.token_v2",
            "    password: String,",
            "max_token_count = tokens2.len",
            "const HEAD: &str = \"-----BEGIN PRIVATE KEY-----\";\nfn main() {}\n",
            "a key file ends with -----END PRIVATE KEY----- on its own line",
        ] {
            assert_eq!(shown(text), text);
        }
    }
}
