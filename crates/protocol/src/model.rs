//! Model selection, shared by `config.toml`, workspace settings and the IPC boundary.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use url::{Host, Url};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "provider", rename_all = "kebab-case", deny_unknown_fields)]
pub enum ModelSettings {
    /// A scripted stand-in. It is never a live model.
    Mock { script: PathBuf },
    OpenaiCompatible {
        name: ModelName,
        endpoint: Endpoint,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        api_key_env: Option<EnvVarName>,
        /// Read the key saved for this endpoint in the desktop keyring.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stored_key: bool,
        /// Whether the server accepts tool definitions.
        #[serde(default = "yes")]
        tools: bool,
        #[serde(default = "yes")]
        streaming: bool,
        #[serde(default = "default_context_tokens")]
        context_tokens: u32,
        #[serde(default = "default_output_tokens")]
        max_output_tokens: u32,
        /// Which server this is, for features outside the common API.
        #[serde(default)]
        server: ServerKind,
        /// How long the server should keep the model loaded, where it supports that.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        keep_alive_secs: Option<u32>,
        /// Requests in flight to this endpoint at once; chosen automatically when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_concurrent: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sign_in: Option<SignIn>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignIn {
    Plan,
    ApiKey,
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ServerKind {
    Ollama,
    LmStudio,
    /// Anthropic's Messages API rather than chat completions.
    Anthropic,
    Chatgpt,
    ClaudeCode,
    #[default]
    Generic,
}

impl ServerKind {
    pub fn app(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => Some("Claude Code"),
            Self::Ollama | Self::LmStudio | Self::Anthropic | Self::Chatgpt | Self::Generic => None,
        }
    }

    pub fn paid_by(self, sign_in: SignIn) -> &'static str {
        match (sign_in, self) {
            (SignIn::Plan, Self::ClaudeCode) => "your Claude plan",
            (SignIn::Plan, _) => "your ChatGPT plan",
            (SignIn::ApiKey, _) => "an API key",
            (SignIn::Other, _) => "another paid service",
        }
    }
}

const fn yes() -> bool {
    true
}

pub const CONTEXT_TOKENS: u32 = 16_384;

const fn default_context_tokens() -> u32 {
    CONTEXT_TOKENS
}

pub const OUTPUT_TOKENS: u32 = 4096;

const fn default_output_tokens() -> u32 {
    OUTPUT_TOKENS
}

impl ModelSettings {
    pub fn openai(name: ModelName, endpoint: Endpoint, api_key_env: Option<EnvVarName>) -> Self {
        Self::OpenaiCompatible {
            name,
            endpoint,
            api_key_env,
            stored_key: false,
            tools: true,
            streaming: true,
            context_tokens: default_context_tokens(),
            max_output_tokens: default_output_tokens(),
            server: ServerKind::Generic,
            keep_alive_secs: None,
            max_concurrent: None,
            sign_in: None,
        }
    }

    /// Whether prompts stay on this machine, judged by the endpoint address.
    /// A local server shares this machine, so it gets one request at a time unless configured.
    pub fn concurrency(&self) -> u32 {
        match self {
            Self::OpenaiCompatible {
                max_concurrent: Some(limit),
                ..
            } => *limit,
            Self::OpenaiCompatible { .. } if !self.is_local() => 2,
            Self::Mock { .. } | Self::OpenaiCompatible { .. } => 1,
        }
    }

    pub fn listed_by(&self) -> Option<(crate::HostedProvider, String)> {
        match self {
            Self::OpenaiCompatible {
                endpoint,
                server,
                api_key_env,
                stored_key,
                name,
                ..
            } if !self.is_local() && !self.signs_in() => {
                let provider = crate::HostedProvider {
                    endpoint: endpoint.clone(),
                    server: *server,
                    api_key_env: api_key_env.clone(),
                    stored_key: *stored_key,
                };
                Some((provider, name.as_str().to_owned()))
            }
            _ => None,
        }
    }

    pub fn is_local(&self) -> bool {
        match self {
            Self::Mock { .. } => true,
            Self::OpenaiCompatible { endpoint, .. } => !self.signs_in() && endpoint.is_loopback(),
        }
    }

    pub fn uses_plan(&self) -> bool {
        matches!(
            self,
            Self::OpenaiCompatible {
                server: ServerKind::Chatgpt,
                ..
            }
        )
    }

    pub fn app(&self) -> Option<&'static str> {
        match self {
            Self::Mock { .. } => None,
            Self::OpenaiCompatible { server, .. } => server.app(),
        }
    }

    pub fn signs_in(&self) -> bool {
        self.uses_plan() || self.app().is_some()
    }

    /// `(context_tokens, max_output_tokens)`.
    pub fn token_limits(&self) -> (u32, u32) {
        match self {
            Self::Mock { .. } => (default_context_tokens(), default_output_tokens()),
            Self::OpenaiCompatible {
                context_tokens,
                max_output_tokens,
                ..
            } => (*context_tokens, *max_output_tokens),
        }
    }

    pub fn validate(&self) -> Result<(), &'static str> {
        let (context, output) = self.token_limits();
        if output == 0 || context <= output {
            return Err("context_tokens must be larger than max_output_tokens");
        }
        if matches!(
            self,
            Self::OpenaiCompatible {
                max_concurrent: Some(0),
                ..
            }
        ) {
            return Err("max_concurrent must be at least 1");
        }
        if self.signs_in()
            && !matches!(
                self,
                Self::OpenaiCompatible {
                    api_key_env: None,
                    stored_key: false,
                    ..
                }
            )
        {
            return Err(match self.uses_plan() {
                true => "a ChatGPT plan is used by signing in, not with an API key",
                false => "Claude Code signs in by itself, not with a key from Ren",
            });
        }
        if self.app().is_none()
            && matches!(
                self,
                Self::OpenaiCompatible {
                    sign_in: Some(_),
                    ..
                }
            )
        {
            return Err("sign_in is only for Claude Code");
        }
        Ok(())
    }

    pub fn place(&self) -> String {
        match self {
            Self::Mock { script } => script.display().to_string(),
            Self::OpenaiCompatible { server, .. } if let Some(app) = server.app() => app.to_owned(),
            Self::OpenaiCompatible { endpoint, .. } if self.uses_plan() => {
                format!("{} with your ChatGPT plan", endpoint.url())
            }
            Self::OpenaiCompatible { endpoint, .. } => endpoint.url().to_string(),
        }
    }

    /// Names the model that produced a conversation turn, to tell whether it can be replayed.
    pub fn identity(&self) -> String {
        match self {
            Self::Mock { .. } => "mock".to_owned(),
            Self::OpenaiCompatible { name, endpoint, .. } => {
                let plan = if self.uses_plan() { " chatgpt" } else { "" };
                format!("{} {}{plan}", endpoint.url(), name.as_str())
            }
        }
    }

    /// Where prompts and tool results go, in words.
    pub fn describe(&self) -> String {
        match self {
            Self::Mock { .. } => "mock (scripted, not a live model)".to_owned(),
            Self::OpenaiCompatible {
                name,
                server,
                sign_in,
                ..
            } if let Some(app) = server.app() => match sign_in {
                Some(kind) => {
                    format!(
                        "{} through {app}, on {}",
                        name.as_str(),
                        server.paid_by(*kind)
                    )
                }
                None => format!("{} through {app}", name.as_str()),
            },
            Self::OpenaiCompatible { name, endpoint, .. } => match self.uses_plan() {
                true => format!("{} on your ChatGPT plan", name.as_str()),
                false => format!("{} at {}", name.as_str(), endpoint.url()),
            },
        }
    }
}

macro_rules! string_newtype {
    ($name:ident) => {
        #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
    };
}

string_newtype!(ModelName);
string_newtype!(EnvVarName);

impl TryFrom<String> for ModelName {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() || value.len() > 200 {
            return Err("model name must be 1-200 characters");
        }
        Ok(Self(value))
    }
}

/// Restrictive so a pasted key is rejected.
impl TryFrom<String> for EnvVarName {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let mut chars = value.chars();
        let valid = chars
            .next()
            .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
            && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !valid {
            return Err("api_key_env must be an environment variable name, not a key");
        }
        Ok(Self(value))
    }
}

/// An HTTP(S) base URL that cannot carry credentials.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Endpoint(Url);

impl Endpoint {
    pub fn url(&self) -> &Url {
        &self.0
    }

    pub fn is_loopback(&self) -> bool {
        match self.0.host() {
            Some(Host::Domain(domain)) => domain == "localhost",
            Some(Host::Ipv4(address)) => address.is_loopback(),
            Some(Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        }
    }

    /// The URL of `path` below this base.
    pub fn join(&self, path: &str) -> String {
        format!("{}/{path}", self.0.as_str().trim_end_matches('/'))
    }
}

impl From<Endpoint> for String {
    fn from(value: Endpoint) -> Self {
        value.0.into()
    }
}

impl TryFrom<String> for Endpoint {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let url = Url::parse(&value).map_err(
            |_| "that is not a web address; it should look like https://models.example/v1",
        )?;
        if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
            return Err("endpoint must be an http or https URL with a host");
        }
        if !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(
                "endpoint must not contain credentials, a query or a fragment; use api_key_env",
            );
        }
        Ok(Self(url))
    }
}
