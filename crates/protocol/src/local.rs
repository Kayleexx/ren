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
