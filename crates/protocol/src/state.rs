//! Lifecycle state machines. Task, attempt and external-operation state are deliberately separate.

use serde::{Deserialize, Serialize};

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("{machine} cannot move from {from} to {to}")]
pub struct InvalidTransition {
    pub machine: &'static str,
    pub from: &'static str,
    pub to: &'static str,
}

macro_rules! states {
    ($name:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($variant),+
        }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),+];

            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text),+
                }
            }

            pub fn parse(text: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|state| state.as_str() == text)
            }

            pub fn transition(self, next: Self) -> Result<Self, InvalidTransition> {
                if self.allows(next) {
                    Ok(next)
                } else {
                    Err(InvalidTransition {
                        machine: stringify!($name),
                        from: self.as_str(),
                        to: next.as_str(),
                    })
                }
            }
        }
    };
}

states!(AgentState {
    Created => "created",
    Ready => "ready",
    Active => "active",
    Resting => "resting",
    Disabled => "disabled",
});

impl AgentState {
    const fn allows(self, next: Self) -> bool {
        use AgentState::{Active, Created, Disabled, Ready, Resting};
        match self {
            Created => matches!(next, Ready | Disabled),
            Ready => matches!(next, Active | Resting | Disabled),
            Active => matches!(next, Ready | Resting | Disabled),
            Resting => matches!(next, Ready | Disabled),
            Disabled => matches!(next, Ready),
        }
    }
}

states!(RunState {
    Queued => "queued",
    Running => "running",
    Waiting => "waiting",
    Completed => "completed",
    Failed => "failed",
    Cancelled => "cancelled",
});

impl RunState {
    const fn allows(self, next: Self) -> bool {
        use RunState::{Cancelled, Completed, Failed, Queued, Running, Waiting};
        match self {
            Queued => matches!(next, Running | Failed | Cancelled),
            Running => matches!(next, Queued | Waiting | Completed | Failed | Cancelled),
            Waiting => matches!(next, Queued | Running | Failed | Cancelled),
            Completed | Failed | Cancelled => false,
        }
    }
}

states!(AttemptState {
    Running => "running",
    Succeeded => "succeeded",
    Failed => "failed",
    Cancelled => "cancelled",
    Abandoned => "abandoned",
    Stale => "stale",
});

impl AttemptState {
    const fn allows(self, next: Self) -> bool {
        use AttemptState::{Abandoned, Cancelled, Failed, Running, Stale, Succeeded};
        match self {
            Running => matches!(next, Succeeded | Failed | Cancelled | Abandoned | Stale),
            Succeeded | Failed | Cancelled | Abandoned | Stale => false,
        }
    }
}

states!(InvocationState {
    Intent => "intent",
    Completed => "completed",
    Failed => "failed",
    Interrupted => "interrupted",
});

impl InvocationState {
    const fn allows(self, next: Self) -> bool {
        use InvocationState::{Completed, Failed, Intent, Interrupted};
        match self {
            Intent => matches!(next, Completed | Failed | Interrupted),
            Completed | Failed | Interrupted => false,
        }
    }
}

// An unknown outcome is resolved by reconciliation; it never returns to intent for a blind replay.
states!(OperationState {
    Intent => "intent",
    Succeeded => "succeeded",
    Failed => "failed",
    NeedsResolution => "needs_resolution",
});

impl OperationState {
    const fn allows(self, next: Self) -> bool {
        use OperationState::{Failed, Intent, NeedsResolution, Succeeded};
        match self {
            Intent => matches!(next, Succeeded | Failed | NeedsResolution),
            NeedsResolution => matches!(next, Succeeded | Failed),
            Succeeded | Failed => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitReason {
    Input,
    Permission,
    Resources,
    Dependency,
}

impl WaitReason {
    pub const ALL: &[Self] = &[
        Self::Input,
        Self::Permission,
        Self::Resources,
        Self::Dependency,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Permission => "permission",
            Self::Resources => "resources",
            Self::Dependency => "dependency",
        }
    }
}

/// A waiting task always carries its reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskState {
    Pending,
    Ready,
    Running,
    Waiting(WaitReason),
    Completed,
    Failed,
    Cancelled,
    Superseded,
}

impl TaskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::Waiting(_) => "waiting",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Superseded => "superseded",
        }
    }

    pub const fn wait_reason(self) -> Option<WaitReason> {
        match self {
            Self::Waiting(reason) => Some(reason),
            Self::Pending
            | Self::Ready
            | Self::Running
            | Self::Completed
            | Self::Failed
            | Self::Cancelled
            | Self::Superseded => None,
        }
    }

    pub fn transition(self, next: Self) -> Result<Self, InvalidTransition> {
        use TaskState::{
            Cancelled, Completed, Failed, Pending, Ready, Running, Superseded, Waiting,
        };
        let allowed = match self {
            Pending => matches!(next, Ready | Failed | Cancelled | Superseded),
            Ready => matches!(next, Pending | Running | Failed | Cancelled | Superseded),
            Running => matches!(
                next,
                Ready | Waiting(_) | Completed | Failed | Cancelled | Superseded
            ),
            Waiting(_) => matches!(next, Ready | Failed | Cancelled | Superseded),
            Completed => matches!(next, Superseded),
            Failed | Cancelled | Superseded => false,
        };
        if allowed {
            Ok(next)
        } else {
            Err(InvalidTransition {
                machine: "TaskState",
                from: self.as_str(),
                to: next.as_str(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_never_restart() {
        for next in RunState::ALL {
            assert!(RunState::Completed.transition(*next).is_err());
            assert!(RunState::Cancelled.transition(*next).is_err());
        }
        for next in AttemptState::ALL {
            assert!(AttemptState::Abandoned.transition(*next).is_err());
        }
        assert!(TaskState::Cancelled.transition(TaskState::Ready).is_err());
    }

    #[test]
    fn unknown_effects_cannot_be_replayed() {
        let unknown = OperationState::NeedsResolution;
        assert!(unknown.transition(OperationState::Intent).is_err());
        assert!(unknown.transition(OperationState::Succeeded).is_ok());
    }

    #[test]
    fn completed_task_can_only_be_superseded() {
        let done = TaskState::Completed;
        assert!(done.transition(TaskState::Superseded).is_ok());
        assert!(done.transition(TaskState::Running).is_err());
    }
}
