//! Remembered knowledge as clients see it.

use crate::{AgentName, MemoryId, RunId, Timestamp};
use serde::{Deserialize, Deserializer, Serialize};

pub const MAX_MEMORY_CHARS: usize = 2_000;
pub const MAX_TOPICS: usize = 5;
pub const MAX_TOPIC_CHARS: usize = 32;

macro_rules! words {
    ($(#[$doc:meta])* $name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            pub fn parse(text: &str) -> Option<Self> {
                match text {
                    $($text => Some(Self::$variant),)+
                    _ => None,
                }
            }
        }
    };
}

words!(MemoryKind {
    Experience => "experience",
    Fact => "fact",
    Method => "method",
});

words!(
    /// How soon a change must reach running work. Only the user makes something a rule.
    Urgency {
        Knowledge => "knowledge",
        Decision => "decision",
        Rule => "rule",
    }
);

words!(MemoryStatus {
    Current => "current",
    Proposed => "proposed",
    Superseded => "superseded",
    Forgotten => "forgotten",
});

words!(
    /// Who wrote a revision.
    Author {
        User => "user",
        Agent => "agent",
        Learned => "learned",
    }
);

/// Topics are lowercase words joined by `-` or `_`.
pub fn topic(text: &str) -> Option<String> {
    let text = text.trim().to_lowercase().replace(' ', "-");
    let valid = !text.is_empty()
        && text.chars().count() <= MAX_TOPIC_CHARS
        && text
            .chars()
            .all(|c| c.is_alphanumeric() || "-_".contains(c));
    valid.then_some(text)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryView {
    pub id: MemoryId,
    pub revision: u32,
    pub kind: MemoryKind,
    pub urgency: Urgency,
    pub status: MemoryStatus,
    /// The agent it is private to; `None` is shared with the project.
    pub owner: Option<AgentName>,
    pub content: String,
    pub topics: Vec<String>,
    pub author: Author,
    pub updated_at: Timestamp,
    /// The note a proposal would change.
    pub replaces: Option<MemoryId>,
    pub stale: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RevisionView {
    pub revision: u32,
    pub content: String,
    pub urgency: Urgency,
    pub owner: Option<AgentName>,
    pub topics: Vec<String>,
    pub author: Author,
    pub recorded_at: Timestamp,
}

/// Where a revision came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceView {
    pub revision: u32,
    pub run: Option<RunId>,
    /// What was asked in that run, or the file read.
    pub source: String,
    pub quote: Option<String>,
    pub observed_at: Timestamp,
}

/// A task that was given this note. It does not show the model relied on it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UseView {
    pub run: RunId,
    pub agent: AgentName,
    pub input: String,
    pub refreshed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDetail {
    pub memory: MemoryView,
    pub revisions: Vec<RevisionView>,
    pub evidence: Vec<EvidenceView>,
    pub used_by: Vec<UseView>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryChange {
    pub memory: MemoryId,
    pub status: MemoryStatus,
    pub kind: MemoryKind,
    pub previous: Option<String>,
    pub revision: RevisionView,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryDraft {
    pub content: String,
    pub kind: MemoryKind,
    pub urgency: Urgency,
    pub owner: Option<AgentName>,
    pub topics: Vec<String>,
}

/// A user's correction; absent fields stay as they are.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemoryEdit {
    pub content: Option<String>,
    pub urgency: Option<Urgency>,
    /// `Some(None)` shares it with the project.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub owner: Option<Option<AgentName>>,
    pub topics: Option<Vec<String>>,
}

fn present<'de, T: Deserialize<'de>, D: Deserializer<'de>>(
    value: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(value).map(Some)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningMode {
    #[default]
    Auto,
    On,
    Manual,
    Off,
}

impl LearningMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::On => "on",
            Self::Manual => "manual",
            Self::Off => "off",
        }
    }
}

/// Learning from finished conversations, which costs model calls.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningView {
    pub enabled: bool,
    pub mode: LearningMode,
    pub hosted: bool,
    pub daily_limit: u64,
    pub used_today: u64,
    pub last_dream: Option<crate::Timestamp>,
    pub dream_suggestions: u32,
    pub dream_tokens: u64,
    pub dreaming: bool,
    pub review_first: bool,
    pub pending: u32,
    #[serde(default)]
    pub agents: Vec<AgentName>,
    pub last_error: Option<String>,
    #[serde(default)]
    pub connection_proposals: u32,
    #[serde(default)]
    pub last_usage: Option<LearningUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LearningUsage {
    pub estimated_input: usize,
    pub reported_input: Option<u64>,
    pub reported_output: Option<u64>,
    pub cached_input: Option<u64>,
    pub proposed_connections: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionQuery {
    pub memory: Option<MemoryId>,
    pub entity: Option<String>,
    pub alias: Option<String>,
    pub private: Option<bool>,
    pub valid_at: Option<Timestamp>,
    pub recorded_through: Option<i64>,
    #[serde(default)]
    pub before: Option<i64>,
    #[serde(default)]
    pub periods: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionClaim {
    pub memory: MemoryId,
    pub revision: u32,
    pub recorded_sequence: i64,
    pub recorded_at: Timestamp,
    pub subject: String,
    pub subject_label: String,
    pub predicate: String,
    pub object: String,
    pub object_label: String,
    pub valid_from: Option<Timestamp>,
    pub valid_until: Option<Timestamp>,
    pub private: bool,
    pub conflicting: bool,
    pub evidence: Option<ConnectionEvidence>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionEvidence {
    pub locator: String,
    pub sha256: String,
    pub observed_at: Timestamp,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConnectionsView {
    pub claims: Vec<ConnectionClaim>,
    pub lagging: bool,
    pub limited: bool,
    #[serde(default)]
    pub next: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntityMatch {
    pub entity: String,
    pub name: String,
    pub private: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntitiesView {
    pub matches: Vec<EntityMatch>,
    pub more: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edit_that_shares_a_note_survives_the_wire() -> Result<(), serde_json::Error> {
        let named = serde_json::from_str("\"sora\"")?;
        for owner in [None, Some(None), Some(Some(named))] {
            let edit = MemoryEdit {
                owner,
                ..MemoryEdit::default()
            };
            let sent = serde_json::to_string(&edit)?;
            assert_eq!(serde_json::from_str::<MemoryEdit>(&sent)?, edit, "{sent}");
        }
        Ok(())
    }
}
