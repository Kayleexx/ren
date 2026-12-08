use serde::{Deserialize, Serialize};

/// Failure classes mapped to CLI exit codes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCategory {
    Execution,
    Storage,
    Protocol,
    Usage,
    Config,
    Blocked,
    DaemonUnavailable,
    Interrupted,
}

impl ErrorCategory {
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::Execution | Self::Storage | Self::Protocol => 1,
            Self::Usage | Self::Config => 2,
            Self::Blocked => 3,
            Self::DaemonUnavailable => 4,
            Self::Interrupted => 130,
        }
    }
}

/// Why the daemon refused a request, so clients can offer the right next step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    NotSetUp,
    UnknownAgent,
    DuplicateName,
    /// It changed since the caller read it, or already exists.
    Conflict,
    NotFound,
    InvalidInput,
    QueueFull,
    ModelUnavailable,
    Storage,
    Protocol,
    ShuttingDown,
}

impl ErrorKind {
    pub const fn category(self) -> ErrorCategory {
        match self {
            Self::NotSetUp | Self::ModelUnavailable => ErrorCategory::Config,
            Self::UnknownAgent
            | Self::DuplicateName
            | Self::Conflict
            | Self::NotFound
            | Self::InvalidInput => ErrorCategory::Usage,
            Self::QueueFull => ErrorCategory::Blocked,
            Self::Storage => ErrorCategory::Storage,
            Self::Protocol => ErrorCategory::Protocol,
            Self::ShuttingDown => ErrorCategory::DaemonUnavailable,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub kind: ErrorKind,
    pub message: String,
}
