//! `rend`, the Ren daemon.

mod server;

use clap::Parser;
use protocol::{DaemonStatus, ErrorCategory, EventKind};
use runtime::{
    clock::SystemClock,
    config::{Config, ConfigError},
    id::SystemIds,
    paths::{self, DataDir, PathError},
    storage::{Database, Migration, SCHEMA_VERSION, StorageError},
};
use std::{env, io, path::PathBuf, process::ExitCode};

#[derive(Debug, Parser)]
#[command(name = "rend", version, about = "The Ren daemon")]
struct Args {
    /// Data directory [env: REN_DATA_DIR]
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Config file [env: REN_CONFIG]
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
enum DaemonError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error("cannot {action}: {source}")]
    Io {
        action: &'static str,
        source: io::Error,
    },
}

impl DaemonError {
    fn category(&self) -> ErrorCategory {
        match self {
            Self::Path(PathError::AlreadyRunning { .. }) => ErrorCategory::Execution,
            Self::Path(PathError::Io { .. }) => ErrorCategory::Storage,
            Self::Path(_) | Self::Config(_) => ErrorCategory::Config,
            Self::Storage(_) => ErrorCategory::Storage,
            Self::Io { .. } => ErrorCategory::Execution,
        }
    }
}

fn main() -> ExitCode {
    let args = Args::parse();
    tracing_subscriber::fmt()
        .with_writer(io::stderr)
        .with_ansi(false)
        .init();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "daemon stopped");
            ExitCode::from(error.category().exit_code())
        }
    }
}

fn run(args: Args) -> Result<(), DaemonError> {
    let env = |name: &str| env::var_os(name);
    // Validated before taking ownership so a bad config changes nothing on disk.
    Config::load(&paths::config_path(args.config, env)?)?;

    let lock = DataDir::resolve(args.data_dir, env)?.lock()?;
    let (mut database, migration) = Database::open(&lock)?;
    match migration {
        Migration::Initialized { to } => tracing::info!(schema = to, "initialized new database"),
        Migration::Upgraded { from, to } => tracing::info!(from, to, "upgraded database"),
        Migration::Current { version } => tracing::debug!(schema = version, "database is current"),
    }

    let status = DaemonStatus {
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        pid: std::process::id(),
        schema_version: SCHEMA_VERSION,
    };
    let socket = server::Socket::bind(&lock)?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|source| DaemonError::Io {
            action: "start the async runtime",
            source,
        })?;

    let mut record =
        |kind| database.write(|tx| Database::append_event(tx, &SystemIds, &SystemClock, kind));
    record(EventKind::DaemonStarted)?;
    runtime.block_on(server::serve(&socket, status))?;
    record(EventKind::DaemonStopped)?;
    Ok(())
}
