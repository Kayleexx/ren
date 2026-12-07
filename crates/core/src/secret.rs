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

/// Removes every occurrence of each sensitive value from `text`.
pub fn redact<'a>(text: &str, sensitive: impl IntoIterator<Item = &'a str>) -> String {
    let mut values: Vec<&str> = sensitive
        .into_iter()
        .filter(|value| !value.is_empty())
        .collect();
    // Longest first, so a value containing another is not left partly visible.
    values.sort_unstable_by_key(|value| std::cmp::Reverse(value.len()));
    values
        .into_iter()
        .fold(text.to_owned(), |text, value| text.replace(value, REDACTED))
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
}
