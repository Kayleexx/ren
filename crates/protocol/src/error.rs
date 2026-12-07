use serde::{Deserialize, Serialize};

/// Failure classes shared across the IPC boundary and mapped to CLI exit codes.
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
