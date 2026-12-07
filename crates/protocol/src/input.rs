//! User-supplied text, validated wherever it is constructed or deserialized.

use serde::{Deserialize, Serialize};
use std::fmt;

const MAX_NAME_CHARS: usize = 32;
pub const MAX_PURPOSE_CHARS: usize = 2000;
pub const MAX_TASK_BYTES: usize = 64 * 1024;

macro_rules! validated {
    ($name:ident, $validate:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl TryFrom<String> for $name {
            type Error = &'static str;

            fn try_from(value: String) -> Result<Self, Self::Error> {
                $validate(&value)?;
                Ok(Self(value))
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.pad(&self.0)
            }
        }
    };
}

validated!(AgentName, name);
validated!(Purpose, purpose);
validated!(TaskText, task);

impl AgentName {
    /// The reserved default agent of every workspace.
    pub fn main() -> Self {
        Self("main".to_owned())
    }

    pub fn is_main(&self) -> bool {
        self.0.eq_ignore_ascii_case("main")
    }
}

fn name(value: &str) -> Result<(), &'static str> {
    let portable = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    if value.is_empty() || value.len() > MAX_NAME_CHARS || !value.chars().all(portable) {
        return Err("agent names are 1-32 characters from a-z, A-Z, 0-9, _ and -");
    }
    Ok(())
}

fn purpose(value: &str) -> Result<(), &'static str> {
    if value.trim().is_empty() {
        return Err("purpose must not be empty");
    }
    if value.chars().count() > MAX_PURPOSE_CHARS {
        return Err("purpose is longer than 2000 characters");
    }
    Ok(())
}

fn task(value: &str) -> Result<(), &'static str> {
    if value.trim().is_empty() {
        return Err("task must not be empty");
    }
    if value.len() > MAX_TASK_BYTES {
        return Err("task is larger than 64 KiB");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_purposes_and_tasks_are_bounded() {
        for bad in ["", "a b", "@sora", "é", &"x".repeat(33)] {
            assert!(AgentName::try_from(bad.to_owned()).is_err(), "{bad}");
        }
        assert!(AgentName::try_from("Sora_2-b".to_owned()).is_ok());
        assert!(Purpose::try_from("  ".to_owned()).is_err());
        assert!(Purpose::try_from("x".repeat(MAX_PURPOSE_CHARS + 1)).is_err());
        assert!(TaskText::try_from("\n".to_owned()).is_err());
        assert!(TaskText::try_from("x".repeat(MAX_TASK_BYTES + 1)).is_err());
        assert!(TaskText::try_from("日本語 @x /y".to_owned()).is_ok());
    }
}
