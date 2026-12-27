//! Read-only installation checks. Output never includes credential values.

use crate::client::{Client, ClientError, expect_reply};
use protocol::{ErrorCategory, ModelSettings, Request};
use runtime::{
    config::{Config, ConfigPath},
    model,
    paths::{self, DataDir},
    resource,
    storage::{Database, Inspection, SCHEMA_VERSION, backup},
};
use std::{
    env, fs,
    path::{Path, PathBuf},
};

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

    println!("      {}", sandbox_line());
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
    if let Some(warning) = config.warning(location) {
        println!("      {warning}");
    }
}

fn untested(what: &str, path: &Path) {
    let system = resource::file_system(path);
    if system
        .as_deref()
        .is_some_and(|system| resource::TESTED_SYSTEMS.contains(&system))
    {
        return;
    }
    println!(
        "warn  {:<16}{what} is on {}; saving through a power cut is only tested on {}",
        "disk",
        system.unwrap_or_else(|| "an unknown disk type".to_owned()),
        resource::TESTED_SYSTEMS.join(" and ")
    );
}

async fn check_data(report: &mut Report, directory: &DataDir) {
    let path = directory.path().display();
    untested("Ren's saved data", directory.path());
    if let Ok(here) = env::current_dir() {
        untested("this project", &here);
    }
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
        .map_err(|error| {
            let damage = error
                .is_damage()
                .then(|| backup::damage(&directory.database_path()));
            match damage.flatten() {
                Some(damage) => {
                    let message = ClientError::Damaged(Box::new(damage)).to_string();
                    failure(ErrorCategory::Storage)(&message)
                }
                None => failure(ErrorCategory::Storage)(&error),
            }
        });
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
        Ok(Some(model)) => {
            if let Some(line) = contacting(&model) {
                println!("      {line}");
            }
            match model.signs_in() {
                true => Ok(format!("{}, not contacted", model.describe())),
                false => model::check(&model).await.map(|()| model.describe()),
            }
        }
        Err(error) => Err(error),
    };
    report.check(
        "workspace model",
        checked.map_err(|error| failure(ErrorCategory::Config)(&error)),
    );
}

fn contacting(model: &ModelSettings) -> Option<String> {
    if model.signs_in() {
        return None;
    }
    let ModelSettings::OpenaiCompatible {
        endpoint,
        api_key_env,
        stored_key,
        ..
    } = model
    else {
        return None;
    };
    let key = match api_key_env {
        _ if *stored_key => "your key from the desktop keyring".to_owned(),
        Some(variable) => format!("your key from ${}", variable.as_str()),
        None => "no key".to_owned(),
    };
    Some(format!("contacting {} with {key}", endpoint.url()))
}

fn sandbox_line() -> String {
    let tried = std::process::Command::new("/usr/bin/bwrap")
        .args(["--unshare-all", "--ro-bind", "/", "/", "true"])
        .output();
    let restricted = "/proc/sys/kernel/apparmor_restrict_unprivileged_userns";
    let why = match tried {
        Ok(tried) if tried.status.success() => return "test sandbox    ready".to_owned(),
        Err(_) => "bubblewrap is not installed. Install the `bubblewrap` package.",
        Ok(_) if std::fs::read_to_string(restricted).is_ok_and(|on| on.trim() == "1") => {
            "Ubuntu's AppArmor blocks it. To allow it:\n      printf 'abi <abi/4.0>,\\ninclude <tunables/global>\\nprofile bwrap /usr/bin/bwrap flags=(unconfined) {\\n  userns,\\n}\\n' | sudo tee /etc/apparmor.d/bwrap && sudo systemctl reload apparmor"
        }
        Ok(_) => "this computer does not allow user namespaces.",
    };
    format!("test sandbox    not available, so tests are not run: {why}")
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
