//! What local inference discovery and verification report.

use crate::{Endpoint, EnvVarName, ModelSettings, ServerKind, SignIn};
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

/// How to reach a hosted provider. The key itself never crosses this protocol.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedProvider {
    pub endpoint: Endpoint,
    pub server: ServerKind,
    pub api_key_env: Option<EnvVarName>,
    pub stored_key: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanView {
    pub access: HostedProvider,
    pub signed_in: bool,
    pub account: Option<String>,
}

/// What a provider's own API says a model costs. Most say nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Price {
    #[default]
    Unknown,
    Free,
    Plan,
    /// Millionths of a US dollar per million tokens.
    Paid {
        input: u64,
        output: u64,
    },
}

/// A hosted model. `None` means the provider does not say.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteModel {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub tools: Option<bool>,
    pub price: Price,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelList {
    pub models: Vec<RemoteModel>,
    /// When the provider was last asked, in Unix milliseconds.
    pub fetched_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<AppSignIn>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSignIn {
    pub kind: SignIn,
    pub label: String,
}
