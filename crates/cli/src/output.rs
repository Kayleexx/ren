//! Terminal-safe text and machine output.

use crate::client::ClientError;
use protocol::{ErrorKind, RunView};
use serde::Serialize;

const JSON_VERSION: u32 = 1;

/// Removes control characters, so untrusted output cannot send escape sequences.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' => Some('\n'),
            '\t' => Some(' '),
            // Bidirectional overrides can disguise what a line says.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

/// One line, at most `limit` characters.
pub(crate) fn line(text: &str, limit: usize) -> String {
    let flat = clean(text).replace('\n', " ");
    match flat.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &flat[..end]),
        None => flat,
    }
}

pub(crate) fn json<T: Serialize>(key: &str, value: &T) {
    let object = serde_json::json!({ "version": JSON_VERSION, key: value });
    println!("{object}");
}

pub(crate) fn error(machine: bool, error: &ClientError) -> u8 {
    if machine {
        let kind = match error {
            ClientError::Refused(body) => Some(body.kind),
            _ => None,
        };
        #[derive(Serialize)]
        struct Failure {
            kind: Option<ErrorKind>,
            message: String,
        }
        json(
            "error",
            &Failure {
                kind,
                message: error.to_string(),
            },
        );
    } else {
        eprintln!("error: {}", clean(&error.to_string()));
    }
    error.category().exit_code()
}

pub(crate) fn run_line(run: &RunView) -> String {
    let note = run
        .waiting
        .as_deref()
        .map_or_else(String::new, |reason| format!("  ({})", line(reason, 60)));
    format!(
        "{:<10} {} {}@{:<12} {}{note}",
        run.status.as_str(),
        run.id,
        if run.parent.is_some() { "└ " } else { "" },
        run.agent,
        line(&run.input, 60)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_sequences_are_neutralized() {
        assert_eq!(clean("a\u{1b}]0;x\u{7}b\r\n\u{202e}c"), "a]0;xb\nc");
        assert_eq!(line("one\ntwo", 5), "one t…");
    }
}
