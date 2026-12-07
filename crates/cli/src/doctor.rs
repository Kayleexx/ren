//! Read-only installation checks. Output never includes credential values.

use crate::client;
use protocol::ErrorCategory;
use runtime::{
    config::{Config, ConfigPath, ModelConfig},
    model::MockModel,
    paths::{self, DataDir},
    storage::{Database, Inspection, SCHEMA_VERSION},
};
use std::{env, fs, path::PathBuf, process::ExitCode};

struct Failure {
    category: ErrorCategory,
    message: String,
}

fn failure(category: ErrorCategory) -> impl Fn(&dyn std::fmt::Display) -> Failure {
    move |error| Failure {
        category,
        message: error.to_string(),
    }
}

#[derive(Default)]
struct Report {
    failed: Option<ErrorCategory>,
}

impl Report {
    /// Prints one line; the first failure decides the exit code.
    fn check(&mut self, name: &str, result: Result<String, Failure>) {
        match result {
            Ok(detail) => println!("ok    {name:<16}{detail}"),
            Err(failure) => {
                println!("FAIL  {name:<16}{}", failure.message);
                self.failed.get_or_insert(failure.category);
            }
        }
    }
}

pub(crate) fn run(data_dir: Option<PathBuf>, config: Option<PathBuf>) -> ExitCode {
    let env = |name: &str| env::var_os(name);
    let mut report = Report::default();
    println!("ren {}", env!("CARGO_PKG_VERSION"));

    match paths::config_path(config, env) {
        Ok(location) => check_config(&mut report, &location),
        Err(error) => report.check("config", Err(failure(ErrorCategory::Config)(&error))),
    }
    match DataDir::resolve(data_dir, env) {
        Ok(directory) => check_data(&mut report, &directory),
        Err(error) => report.check(
            "data directory",
            Err(failure(ErrorCategory::Config)(&error)),
        ),
    }

    report.failed.map_or(ExitCode::SUCCESS, |category| {
        ExitCode::from(category.exit_code())
    })
}

fn check_config(report: &mut Report, location: &ConfigPath) {
    let path = location.path.display();
    let invalid = failure(ErrorCategory::Config);
    let config = match Config::load(location) {
        Ok(Some(config)) => {
            report.check("config", Ok(path.to_string()));
            config
        }
        Ok(None) => return report.check("config", Ok(format!("none at {path} (optional)"))),
        Err(error) => return report.check("config", Err(invalid(&error))),
    };
    let model = match config.model {
        None => Ok("not configured".to_owned()),
        Some(ModelConfig::Mock { script }) => fs::read_to_string(&script)
            .map_err(|error| invalid(&format!("{}: {error}", script.display())))
            .and_then(|text| MockModel::from_json(&text).map_err(|error| invalid(&error)))
            .map(|_| "mock (scripted, not a live model)".to_owned()),
        Some(ModelConfig::OpenaiCompatible {
            name,
            endpoint,
            api_key_env,
        }) => {
            let summary = format!(
                "{} at {} (connectivity not tested)",
                name.as_str(),
                endpoint.url()
            );
            match api_key_env {
                None => Ok(summary),
                Some(variable) => variable
                    .resolve(|name| env::var_os(name))
                    .map(|_| format!("{summary}, key from ${}", variable.as_str()))
                    .map_err(|error| invalid(&error)),
            }
        }
    };
    report.check("model", model);
}

fn check_data(report: &mut Report, directory: &DataDir) {
    let path = directory.path().display();
    match directory.check() {
        Ok(true) => report.check("data directory", Ok(path.to_string())),
        Ok(false) => {
            return report.check(
                "data directory",
                Ok(format!("{path} (created when rend first starts)")),
            );
        }
        Err(error) => {
            return report.check(
                "data directory",
                Err(failure(ErrorCategory::Config)(&error)),
            );
        }
    }

    let database = Database::inspect(&directory.database_path())
        .map(|inspection| match inspection {
            Inspection::Missing => "created when rend first starts".to_owned(),
            Inspection::Current => format!("schema {SCHEMA_VERSION}"),
            Inspection::UpgradePending { from } => {
                format!("schema {from}, rend will upgrade it to {SCHEMA_VERSION}")
            }
        })
        .map_err(|error| failure(ErrorCategory::Storage)(&error));
    report.check("database", database);

    let daemon = client::status(&directory.socket_path())
        .map(|status| match status {
            None => "not running".to_owned(),
            Some(status) => format!(
                "running, pid {}, version {}",
                status.pid, status.daemon_version
            ),
        })
        .map_err(|error| failure(ErrorCategory::DaemonUnavailable)(&error));
    report.check("daemon", daemon);
}
