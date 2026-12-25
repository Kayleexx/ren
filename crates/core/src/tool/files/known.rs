use regex::bytes::{Regex, RegexBuilder};
use std::collections::BTreeSet;

pub(super) const MAX_FILES: usize = 50;
pub(super) const MAX_FILE_BYTES: u64 = 64 * 1024;
pub(super) const MAX_DEPTH: usize = 3;
pub(super) const MAX_VISITED: usize = 5000;
const MAX_VALUES: usize = 2000;
const MAX_PER_FILE: usize = 200;
const MIN_VALUE: usize = 8;
const MAX_VALUE: usize = 4096;

const ENVIRONMENTS: [&str; 7] = [
    "local",
    "production",
    "prod",
    "staging",
    "development",
    "dev",
    "test",
];
const SETTINGS: [&str; 8] = [
    ".yaml",
    ".yml",
    ".json",
    ".toml",
    ".ini",
    ".txt",
    ".properties",
    ".env",
];

pub(super) fn secret_settings(lower: &str) -> bool {
    lower.ends_with(".env")
        || lower
            .strip_prefix("env.")
            .is_some_and(|rest| ENVIRONMENTS.contains(&rest))
        || lower.contains("secret") && SETTINGS.iter().any(|end| lower.ends_with(end))
}

pub(super) fn holds_secrets(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let settings = name.strip_prefix("credentials").is_some_and(|rest| {
        ["", ".json", ".toml", ".yml", ".yaml", ".ini", ".env"].contains(&rest)
    });
    name.starts_with(".env") && !name.ends_with(".example") && !name.ends_with(".sample")
        || settings
        || secret_settings(&name)
        || ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].contains(&name.as_str())
        || name.ends_with(".pem")
        || name.ends_with(".key")
}

fn secret(value: &str) -> bool {
    let plain_word = value
        .chars()
        .all(|c| c.is_ascii_lowercase() || c == '_' || c == '-');
    (MIN_VALUE..=MAX_VALUE).contains(&value.len())
        && !plain_word
        && !value.chars().all(|c| c.is_ascii_digit() || c == '.')
        && !value.starts_with(['/', '.', '~', '$', '<', '{'])
        && (!value.contains("://") || value.contains('@'))
        && !value.starts_with("-----")
}

fn bare(value: &str) -> &str {
    let value = value.trim();
    for quote in ['"', '\''] {
        if let Some(rest) = value.strip_prefix(quote) {
            return rest.split(quote).next().unwrap_or(rest);
        }
    }
    let value = value.split(" #").next().unwrap_or(value).trim();
    value.trim_end_matches(',')
}

fn collect(text: &str, values: &mut BTreeSet<String>) {
    let certificate = text.contains("-----BEGIN") && !text.contains("PRIVATE KEY");
    if certificate {
        return;
    }
    let most = values.len() + MAX_PER_FILE;
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with(['#', ';', '[']) {
            continue;
        }
        let assigned = line
            .split_once('=')
            .filter(|(name, _)| {
                let name = name.trim();
                !name.contains(' ') || name.starts_with("export ")
            })
            .or_else(|| line.split_once(": "))
            .map(|(_, value)| bare(value));
        let whole = line.len() >= 20 && !line.contains([' ', '=', ':']);
        for value in assigned.into_iter().chain(whole.then_some(line)) {
            if secret(value) && values.len() < most.min(MAX_VALUES) {
                values.insert(value.to_owned());
            }
            let password = value
                .split_once("://")
                .and_then(|(_, rest)| rest.split_once('@'))
                .and_then(|(user, _)| user.split_once(':'))
                .map(|(_, password)| password);
            if let Some(password) = password.filter(|p| p.len() >= MIN_VALUE) {
                values.insert(password.to_owned());
            }
        }
    }
}

pub(super) fn pattern(texts: &[String]) -> Option<Regex> {
    let mut values = BTreeSet::new();
    for text in texts {
        collect(text, &mut values);
    }
    if values.is_empty() {
        return None;
    }
    let either: Vec<String> = values.iter().map(|value| regex::escape(value)).collect();
    RegexBuilder::new(&either.join("|"))
        .size_limit(64 * 1024 * 1024)
        .build()
        .ok()
}
