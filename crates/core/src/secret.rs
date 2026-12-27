use std::fmt;

const REDACTED: &str = "[redacted]";

/// A credential held in memory. It is never serialized and never printed.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: String) -> Self {
        Self(value)
    }

    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(REDACTED)
    }
}

const FRAGMENT: usize = 16;

/// Removes every occurrence of each sensitive value from `text`.
pub fn redact<'a>(text: &str, sensitive: impl IntoIterator<Item = &'a str>) -> String {
    let mut values: Vec<&str> = sensitive
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect();
    // Longest first, so a value containing another is not left partly visible.
    values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    values.into_iter().fold(text.to_owned(), |text, value| {
        let mut text = text.replace(value, REDACTED);
        let marks: Vec<usize> = value.char_indices().map(|(at, _)| at).collect();
        for (place, start) in marks.iter().enumerate() {
            let Some(last) = marks.get(place + FRAGMENT - 1) else {
                break;
            };
            let end = last + value[*last..].chars().next().map_or(0, char::len_utf8);
            while let Some(at) = text.find(&value[*start..end]) {
                let same: usize = text[at..]
                    .chars()
                    .zip(value[*start..].chars())
                    .take_while(|(a, b)| a == b)
                    .map(|(a, _)| a.len_utf8())
                    .sum();
                text.replace_range(at..at + same, REDACTED);
            }
        }
        text
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_and_redaction_hide_values() {
        let secret = Secret::new("sk-live-123".into());
        assert_eq!(format!("{secret:?}"), "[redacted]");
        assert_eq!(
            redact(
                "bad sk-live-123 and sk-live",
                ["sk-live", "sk-live-123", ""]
            ),
            "bad [redacted] and [redacted]"
        );
    }

    #[test]
    fn a_long_secret_cut_by_a_range_read_is_still_hidden() {
        let key = concat!("sk-test-", "0123456789abcdefghijklmnopqrstuv");
        for cut in [&key[9..], &key[..30], &key[5..27]] {
            let shown = redact(&format!("x {cut} y"), [key]);
            assert_eq!(shown, format!("x {REDACTED} y"));
        }
    }
}
