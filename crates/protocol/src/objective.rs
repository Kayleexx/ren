use crate::{AgentName, ModelSettings, RunId, Timestamp};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub tokens: u64,
    pub calls: Option<u64>,
    pub active_secs: u64,
    pub deadline: Option<Timestamp>,
    pub helpers: u32,
    #[serde(default)]
    pub review: bool,
    #[serde(default)]
    pub grows: bool,
    #[serde(default)]
    pub edits: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    Quick,
    Standard,
    Large,
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::Quick, Self::Standard, Self::Large];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Quick => "quick",
            Self::Standard => "standard",
            Self::Large => "large",
        }
    }

    pub fn budget(self, model: &ModelSettings) -> Budget {
        let (context, _) = model.token_limits();
        let (calls, minutes) = match self {
            Self::Quick => (50, 30),
            Self::Standard => (200, 120),
            Self::Large => (800, 480),
        };
        Budget {
            tokens: calls * u64::from(context) / 2,
            calls: Some(calls),
            active_secs: minutes * 60,
            deadline: None,
            helpers: if model.is_local() { 2 } else { 4 },
            review: false,
            grows: model.is_local(),
            edits: false,
        }
    }
}

impl Budget {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.tokens == 0 || self.active_secs == 0 || self.helpers == 0 {
            return Err("a goal needs some tokens, time and at least one helper");
        }
        if self.calls == Some(0) {
            return Err("a goal needs at least one model call");
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ObjectiveAction {
    Pause,
    Resume,
    Raise {
        budget: Budget,
    },
    Revise {
        goal: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keep: Vec<String>,
    },
    Add {
        text: String,
    },
    Reword {
        id: String,
        text: String,
    },
    Remove {
        id: String,
    },
    Tie {
        id: String,
    },
    Confirm,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObjectiveStop {
    Paused,
    Budget,
    Stalled,
    Deadline,
    Unavailable,
}

impl ObjectiveStop {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "paused" => Some(Self::Paused),
            "budget" => Some(Self::Budget),
            "stalled" => Some(Self::Stalled),
            "deadline" => Some(Self::Deadline),
            "unavailable" => Some(Self::Unavailable),
            _ => None,
        }
    }

    pub const fn explain(self) -> &'static str {
        match self {
            Self::Paused => "paused by you",
            Self::Budget => {
                "used its approved budget; raise it to continue, or stop it to review any changes"
            }
            Self::Stalled => {
                "stuck: it stopped making progress; resume it, revise it, or stop it to review any changes"
            }
            Self::Unavailable => {
                "the model server stayed unavailable; nothing is lost: resume it, or stop it to review any changes"
            }
            Self::Deadline => {
                "the deadline passed; raise the budget to continue, or stop it to review any changes"
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementState {
    Pending,
    Done,
    Unchecked,
    Blocked,
    Dropped,
}

impl RequirementState {
    pub const fn finished(self) -> bool {
        matches!(self, Self::Done | Self::Unchecked)
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "pending" => Some(Self::Pending),
            "done" => Some(Self::Done),
            "unchecked" => Some(Self::Unchecked),
            "blocked" => Some(Self::Blocked),
            "dropped" => Some(Self::Dropped),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Done => "done",
            Self::Unchecked => "unchecked",
            Self::Blocked => "blocked",
            Self::Dropped => "dropped",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Support {
    Claimed,
    Evidenced,
    Current,
    Reviewed,
    Disputed,
    Found,
    Checked,
}

impl Support {
    pub fn said(self) -> String {
        match self {
            Self::Checked => "checked: your test passed".to_owned(),
            Self::Claimed => "model says so".to_owned(),
            Self::Disputed => "model says so; another agent disagreed".to_owned(),
            other => format!("has a source: {}", other.label()),
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Claimed => "said done, nothing to show for it",
            Self::Evidenced => "shown by its work",
            Self::Current => "shown by its work, unchanged at the end",
            Self::Reviewed => "another agent agreed, not proof",
            Self::Disputed => "another agent disagreed",
            Self::Found => "text found",
            Self::Checked => "your test passed",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequirementView {
    pub id: String,
    pub text: String,
    pub state: RequirementState,
    pub support: Option<Support>,
    pub evidence: Vec<String>,
    pub note: Option<String>,
    pub revision: u32,
    pub check: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tied: bool,
    #[serde(default)]
    pub removed: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reviewed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub waits: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignee: Option<AgentName>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Spent {
    pub tokens: u64,
    pub uncertain_tokens: u64,
    pub cached_tokens: u64,
    pub unreported_calls: u64,
    pub calls: u64,
    pub active_secs: u64,
    pub worker_secs: u64,
    pub wall_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelperView {
    pub run: RunId,
    pub agent: AgentName,
    pub task: String,
    pub done: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjectiveView {
    pub run: RunId,
    pub goal: String,
    pub revision: u32,
    #[serde(default)]
    pub goal_revision: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<String>,
    pub budget: Budget,
    pub spent: Spent,
    pub stop: Option<ObjectiveStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_detail: Option<String>,
    pub requirements: Vec<RequirementView>,
    pub helpers: Vec<HelperView>,
    pub confirmed: bool,
    #[serde(default)]
    pub models: Vec<ModelSpend>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelSpend {
    pub model: String,
    pub hosted: bool,
    pub tokens: u64,
    pub calls: u64,
    pub price: crate::Price,
}

impl ObjectiveView {
    pub fn cost_ceiling(&self) -> Option<(f64, f64)> {
        let mut spent = 0.0;
        let mut dearest = 0.0_f64;
        for model in &self.models {
            let per_token = match model.price {
                crate::Price::Free | crate::Price::Plan => 0.0,
                crate::Price::Paid { input, output } => input.max(output) as f64 / 1e12,
                crate::Price::Unknown => return None,
            };
            spent += model.tokens as f64 * per_token;
            dearest = dearest.max(per_token);
        }
        let left = self.budget.tokens.saturating_sub(self.spent.tokens);
        (!self.models.is_empty()).then_some((spent, spent + left as f64 * dearest))
    }
}

impl ObjectiveView {
    pub fn outstanding(&self) -> usize {
        self.requirements
            .iter()
            .filter(|r| r.state == RequirementState::Pending && r.revision >= self.goal_revision)
            .count()
    }

    pub fn shortfall(&self) -> Option<String> {
        if self.requirements.is_empty() {
            return Some("answered, but no requirements were recorded to check it against".into());
        }
        let kept = || self.requirements.iter().filter(|r| !r.removed);
        let count =
            |wanted: &dyn Fn(&RequirementView) -> bool| kept().filter(|r| wanted(r)).count();
        let parts: Vec<String> = [
            (count(&|r| r.state == RequirementState::Pending), "open"),
            (count(&|r| r.state == RequirementState::Blocked), "blocked"),
            (count(&|r| r.state == RequirementState::Dropped), "dropped"),
            (
                count(&|r| r.state == RequirementState::Unchecked),
                "not checked",
            ),
            (
                count(&|r| r.support == Some(Support::Claimed)),
                "not proven",
            ),
            (count(&|r| r.support == Some(Support::Disputed)), "disputed"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{count} {what}"))
        .collect();
        let part = (!parts.is_empty()).then(|| {
            format!(
                "finished in part: {} of {}",
                parts.join(", "),
                kept().count()
            )
        });
        let said: Vec<String> = part.into_iter().chain(self.second_check()).collect();
        (!said.is_empty()).then(|| said.join("; "))
    }

    fn second_check(&self) -> Option<String> {
        if !self.budget.review {
            return None;
        }
        if self.review.is_none() {
            return Some("the second check did not run".to_owned());
        }
        let silent = self
            .requirements
            .iter()
            .filter(|r| r.state == RequirementState::Done && !r.removed && !r.reviewed)
            .count();
        (silent > 0).then(|| format!("the second check gave no clear answer on {silent}"))
    }

    pub fn active_helpers(&self) -> usize {
        self.helpers.iter().filter(|h| !h.done).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_grow_with_the_model_and_stay_valid() {
        let model = ModelSettings::Mock {
            script: "/s".into(),
        };
        let budgets: Vec<Budget> = Preset::ALL.iter().map(|p| p.budget(&model)).collect();
        assert!(budgets.iter().all(|b| b.validate().is_ok()));
        assert!(budgets.windows(2).all(|w| w[0].tokens < w[1].tokens));
        assert!(
            budgets
                .windows(2)
                .all(|w| w[0].active_secs < w[1].active_secs)
        );
    }
}
