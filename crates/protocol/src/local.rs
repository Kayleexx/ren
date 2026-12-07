//! What local inference discovery and verification report.

use crate::{ModelSettings, ServerKind};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalServer {
    pub server: ServerKind,
    /// OpenAI-compatible base URL.
    pub endpoint: String,
    pub models: Vec<LocalModel>,
}

/// Everything setup can offer: what is running, and what could be downloaded.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    pub servers: Vec<LocalServer>,
    /// Not installed. Can only be fetched when Ollama is running.
    pub downloads: Vec<Download>,
}

/// How a downloadable model suits this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fit {
    Comfortable,
    /// Fits the machine, but not what is free right now.
    Tight,
    TooLarge,
    NoDisk,
    NeedsNewerServer,
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    pub name: String,
    pub size_bytes: u64,
    pub license: String,
    pub about: String,
    pub fit: Fit,
    pub note: String,
    pub recommended: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullProgress {
    pub completed: u64,
    /// Zero until the server says.
    pub total: u64,
}

/// A model the server reports. `None` means the server does not say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalModel {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub tools: Option<bool>,
    pub loaded: bool,
    /// Served through the local daemon but computed elsewhere.
    pub remote: bool,
    /// The best fit for this machine's memory among tool-capable local models.
    pub recommended: bool,
    pub note: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelReport {
    /// The requested settings adjusted to what the server actually provides.
    pub settings: ModelSettings,
    /// What was checked, and what could not be.
    pub findings: Vec<String>,
}
