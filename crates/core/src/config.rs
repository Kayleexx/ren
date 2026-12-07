//! The optional `config.toml`. Unknown settings are rejected rather than ignored.

use crate::secret::{Secret, redact};
use protocol::{EnvVarName, ModelSettings};
use serde::Deserialize;
use std::{ffi::OsString, fs, io, path::PathBuf};

const SECRET_KEYS: [&str; 5] = ["api_key", "apikey", "token", "secret", "password"];

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub model: Option<ModelSettings>,
}

/// Reads the credential named by `variable` from `env`.
pub fn resolve_secret(
    variable: &EnvVarName,
    env: impl Fn(&str) -> Option<OsString>,
) -> Result<Secret, ConfigError> {
    env(variable.as_str())
        .and_then(|value| value.into_string().ok())
        .filter(|value| !value.is_empty())
        .map(Secret::new)
        .ok_or_else(|| ConfigError::MissingSecret {
            variable: variable.as_str().to_owned(),
        })
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read config {path}: {source}")]
    Read { path: PathBuf, source: io::Error },
    #[error("invalid config {path} at line {line}: {message}")]
    Invalid {
        path: PathBuf,
        line: usize,
        message: String,
    },
    #[error(
        "config {path} contains `{key}`; secrets are not stored in config, set api_key_env instead"
    )]
    InlineSecret { path: PathBuf, key: String },
    #[error("environment variable {variable} is not set")]
    MissingSecret { variable: String },
}

/// Where the config is read from. Only an explicitly requested file must exist.
#[derive(Debug)]
pub struct ConfigPath {
    pub path: PathBuf,
    pub explicit: bool,
}

impl Config {
    /// Returns `None` when the default config file does not exist.
    pub fn load(location: &ConfigPath) -> Result<Option<Self>, ConfigError> {
        let path = &location.path;
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !location.explicit => {
                return Ok(None);
            }
            Err(source) => {
                return Err(ConfigError::Read {
                    path: path.clone(),
                    source,
                });
            }
        };
        let invalid = |error: toml::de::Error, values: &[String]| ConfigError::Invalid {
            path: path.clone(),
            line: error.span().map_or(1, |span| {
                1 + text
                    .bytes()
                    .take(span.start)
                    .filter(|b| *b == b'\n')
                    .count()
            }),
            // Only `message`: the full error quotes source lines, which may hold secrets.
            message: redact(error.message(), values.iter().map(String::as_str)),
        };

        let table: toml::Table = toml::from_str(&text).map_err(|error| invalid(error, &[]))?;
        let mut values = Vec::new();
        for (key, value) in &table {
            inspect(key, value, &mut values).map_err(|key| ConfigError::InlineSecret {
                path: path.clone(),
                key,
            })?;
        }
        let mut config: Self = toml::from_str(&text).map_err(|error| invalid(error, &values))?;
        if let (Some(ModelSettings::Mock { script }), Some(directory)) =
            (&mut config.model, path.parent())
        {
            *script = directory.join(&script);
        }
        Ok(Some(config))
    }
}

/// Collects string values for redaction, failing on the first secret-like key.
fn inspect(key: &str, value: &toml::Value, values: &mut Vec<String>) -> Result<(), String> {
    if SECRET_KEYS.contains(&key.to_ascii_lowercase().as_str()) {
        return Err(key.to_owned());
    }
    match value {
        // Errors echo a value only quoted, so short values do not mangle the rest of a message.
        toml::Value::String(text) => values.extend([format!("`{text}`"), format!("{text:?}")]),
        toml::Value::Table(table) => {
            for (key, value) in table {
                inspect(key, value, values)?;
            }
        }
        toml::Value::Array(items) => {
            for item in items {
                inspect(key, item, values)?;
            }
        }
        toml::Value::Integer(_)
        | toml::Value::Float(_)
        | toml::Value::Boolean(_)
        | toml::Value::Datetime(_) => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn load(text: &str) -> Result<Result<Option<Config>, ConfigError>, io::Error> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("config.toml");
        fs::write(&path, text)?;
        Ok(Config::load(&ConfigPath {
            path,
            explicit: true,
        }))
    }

    #[test]
    fn missing_file_is_only_an_error_when_requested() -> TestResult {
        let path = tempfile::tempdir()?.path().join("absent.toml");
        let default = ConfigPath {
            path: path.clone(),
            explicit: false,
        };
        assert!(Config::load(&default)?.is_none());
        let explicit = ConfigPath {
            path,
            explicit: true,
        };
        assert!(matches!(
            Config::load(&explicit),
            Err(ConfigError::Read { .. })
        ));
        Ok(())
    }

    #[test]
    fn valid_endpoint_config_loads() -> TestResult {
        let config = load(
            "[model]\nprovider = \"openai-compatible\"\nname = \"local\"\n\
             endpoint = \"http://localhost:1234/v1\"\n",
        )??;
        assert!(matches!(
            config.and_then(|config| config.model),
            Some(ModelSettings::OpenaiCompatible {
                api_key_env: None,
                ..
            })
        ));
        Ok(())
    }

    #[test]
    fn invalid_configs_are_rejected_without_leaking_secrets() -> TestResult {
        let openai = "[model]\nprovider = \"openai-compatible\"\nname = \"m\"\n";
        let cases = [
            "[model]\napi_key = \"sk-leak\"\n".to_owned(),
            "[model]\nprovider = \"sk-leak\"\n".to_owned(),
            "[model]\nprovider = \"mock\"\nscript = \"a\"\nextra = \"sk-leak\"\n".to_owned(),
            "[memory]\nscope = \"sk-leak\"\n".to_owned(),
            "model = \"sk-leak\"\n".to_owned(),
            "model = sk-leak\n".to_owned(),
            "[model\nname = \"sk-leak\"\n".to_owned(),
            format!("{openai}endpoint = \"http://user:sk-leak@host/v1\"\n"),
            format!("{openai}endpoint = \"ftp://sk-leak\"\n"),
            format!("{openai}endpoint = \"http://h\"\napi_key_env = \"sk-leak\"\n"),
        ];
        for text in cases {
            let Err(error) = load(&text)? else {
                return Err(format!("accepted: {text}").into());
            };
            let shown = format!("{error} {error:?}");
            assert!(!shown.contains("sk-leak"), "leaked in: {shown}");
        }
        Ok(())
    }

    #[test]
    fn short_values_do_not_mangle_the_message() -> TestResult {
        let Err(error) = load("[model]\nprovider = \"mock\"\nscript = \"a\"\nextra = 1\n")? else {
            return Err("accepted an unknown field".into());
        };
        assert!(
            error.to_string().contains("unknown field `extra`"),
            "{error}"
        );
        Ok(())
    }

    #[test]
    fn missing_credential_names_the_variable() -> TestResult {
        let name = EnvVarName::try_from("REN_KEY".to_owned())?;
        assert!(matches!(
            resolve_secret(&name, |_| None),
            Err(ConfigError::MissingSecret { .. })
        ));
        assert_eq!(resolve_secret(&name, |_| Some("k".into()))?.expose(), "k");
        Ok(())
    }
}
