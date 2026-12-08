//! How this machine's workspace looks and moves. Client-only; the daemon never reads it.

use serde::{Deserialize, Serialize};
use std::{io, path::Path};

const FILE: &str = "ui.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ThemeName {
    #[default]
    Midnight,
    Light,
    /// The terminal's own background and colors.
    Terminal,
    Mono,
}

impl ThemeName {
    pub(super) const fn label(self) -> &'static str {
        match self {
            Self::Midnight => "midnight",
            Self::Light => "light",
            Self::Terminal => "terminal colors",
            Self::Mono => "monochrome",
        }
    }

    pub(super) const fn next(self) -> Self {
        match self {
            Self::Midnight => Self::Light,
            Self::Light => Self::Terminal,
            Self::Terminal => Self::Mono,
            Self::Mono => Self::Midnight,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Prefs {
    pub theme: ThemeName,
    pub mascot: bool,
    pub motion: bool,
    /// `j` and `k` also move through lists.
    pub vim: bool,
    pub mouse: bool,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeName::Midnight,
            mascot: true,
            motion: true,
            vim: false,
            mouse: true,
        }
    }
}

impl Prefs {
    /// A missing or damaged file means the defaults.
    pub(super) fn load(directory: &Path) -> Self {
        std::fs::read(directory.join(FILE))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub(super) fn save(self, directory: &Path) -> io::Result<()> {
        std::fs::write(directory.join(FILE), serde_json::to_vec(&self)?)
    }
}
