//! How this machine's workspace looks and moves. Client-only; the daemon never reads it.

use protocol::WorkspaceId;
use serde::{Deserialize, Serialize};
use std::{
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Prefs {
    pub theme: ThemeName,
    pub mascot: bool,
    pub motion: bool,
    /// `j` and `k` also move through lists.
    pub vim: bool,
    pub mouse: bool,
    pub rail: bool,
    pub usage: bool,
    pub quiet: bool,
    pub name: String,
    pub explore: bool,
    pub everything: bool,
    pub models: Vec<protocol::ModelSettings>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeName::Midnight,
            mascot: true,
            motion: true,
            vim: false,
            mouse: true,
            rail: false,
            usage: true,
            quiet: false,
            name: String::new(),
            explore: false,
            everything: false,
            models: Vec::new(),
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

    pub(super) fn save(&self, directory: &Path) -> io::Result<()> {
        std::fs::write(directory.join(FILE), serde_json::to_vec(self)?)
    }
}

const PLACE: &str = "resume.json";

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(super) struct Place {
    pub agent: String,
    pub drafts: std::collections::BTreeMap<String, String>,
    pub helpers: std::collections::BTreeMap<String, String>,
    pub commands: std::collections::BTreeSet<String>,
}

fn places(directory: &Path) -> std::collections::BTreeMap<String, Place> {
    std::fs::read(directory.join(PLACE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

impl Place {
    pub(super) fn load(directory: &Path, workspace: WorkspaceId) -> Self {
        places(directory)
            .remove(&workspace.to_string())
            .unwrap_or_default()
    }

    pub(super) fn save(self, directory: &Path, workspace: WorkspaceId) -> io::Result<()> {
        let mut all = places(directory);
        all.insert(workspace.to_string(), self);
        std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(directory.join(PLACE))?
            .write_all(&serde_json::to_vec(&all)?)
    }
}
