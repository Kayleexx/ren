//! Read-only installation checks. Output never includes credential values.

use crate::client::{Client, ClientError, expect_reply};
use protocol::{ErrorCategory, ModelSettings, Request};
use runtime::{
    config::{Config, ConfigPath, resolve_secret},
    model::{self, MockModel},
    paths::{self, DataDir},
    resource,
    storage::{Database, Inspection, SCHEMA_VERSION},
};
use std::{env, fs, path::PathBuf};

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

pub(crate) async fn run(data_dir: Option<PathBuf>, config: Option<PathBuf>) -> u8 {
    let env = |name: &str| env::var_os(name);
    let mut report = Report::default();
    println!("ren {}", protocol::VERSION);

    match paths::config_path(config, env) {
        Ok(location) => check_config(&mut report, &location),
        Err(error) => report.check("config", Err(failure(ErrorCategory::Config)(&error))),
    }
    match DataDir::resolve(data_dir, env) {
        Ok(directory) => check_data(&mut report, &directory).await,
        Err(error) => report.check(
            "data directory",
            Err(failure(ErrorCategory::Config)(&error)),
        ),
    }

    for line in system_lines() {
        println!("      {line}");
    }
    report.failed.map_or(0, ErrorCategory::exit_code)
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
        Some(ModelSettings::Mock { script }) => fs::read_to_string(&script)
            .map_err(|error| invalid(&format!("{}: {error}", script.display())))
            .and_then(|text| MockModel::from_json(&text).map_err(|error| invalid(&error)))
            .map(|_| "mock (scripted, not a live model)".to_owned()),
        Some(model) => {
            let summary = format!("{} (connectivity not tested)", model.describe());
            match model {
                ModelSettings::OpenaiCompatible {
                    api_key_env: Some(variable),
                    ..
                } => resolve_secret(&variable, |name| env::var_os(name))
                    .map(|_| format!("{summary}, key from ${}", variable.as_str()))
                    .map_err(|error| invalid(&error)),
                _ => Ok(summary),
            }
        }
    };
    report.check("model", model);
}

async fn check_data(report: &mut Report, directory: &DataDir) {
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
    check_workspace_model(report, directory).await;

    let client = Client::new(directory.clone(), None);
    let daemon = match expect_reply!(client.call(Request::Status).await, Status) {
        Err(ClientError::NotRunning) => Ok("not running (started when needed)".to_owned()),
        Ok(status) => Ok(format!(
            "running, pid {}, version {} ({}){}",
            status.pid,
            status.daemon_version,
            status.revision,
            if status.revision == protocol::REVISION {
                ""
            } else {
                "; a different build from this ren, `ren shutdown` to replace it"
            }
        )),
        Err(error) => Err(failure(ErrorCategory::DaemonUnavailable)(&error)),
    };
    report.check("daemon", daemon);
}

async fn check_workspace_model(report: &mut Report, directory: &DataDir) {
    let path = directory.database_path();
    if !matches!(Database::inspect(&path), Ok(Inspection::Current)) {
        return;
    }
    let found = env::current_dir()
        .and_then(fs::canonicalize)
        .map_err(|error| error.to_string())
        .and_then(|here| Database::model_in(&path, &here).map_err(|error| error.to_string()));
    let checked = match found {
        Ok(None) => return,
        Ok(Some(model)) => model::check(&model)
            .await
            .map(|()| model.describe().to_string()),
        Err(error) => Err(error),
    };
    report.check(
        "workspace model",
        checked.map_err(|error| failure(ErrorCategory::Config)(&error)),
    );
}

/// Read-only facts about this machine; Ren adapts to them by itself.
pub(crate) fn system_lines() -> Vec<String> {
    let gib = |bytes: Option<u64>| {
        bytes.map_or_else(
            || "unknown".to_owned(),
            |b| format!("{:.1} GiB", b as f64 / (1024.0 * 1024.0 * 1024.0)),
        )
    };
    let sample = resource::sample();
    let mut lines = vec![
        format!("cpus            {}", sample.cpus),
        format!(
            "memory          {} available of {}",
            gib(sample.memory_available),
            gib(sample.memory_total)
        ),
    ];
    if let Some(stall) = sample.stall_some {
        lines.push(format!("memory stalls   {stall:.1}% of the last 10 s"));
    }
    lines.extend(resource::gpus().into_iter().map(|gpu| {
        let used = gpu
            .vram_used
            .map(|_| format!(" ({} used)", gib(gpu.vram_used)));
        format!(
            "gpu             {}, memory {}{}",
            gpu.vendor,
            gib(gpu.vram_total),
            used.unwrap_or_default()
        )
    }));
    lines
}
