//! `rend`, the Ren daemon.

mod server;

mod forward;

use clap::Parser;
use protocol::{DaemonStatus, ErrorCategory, EventKind};
use runtime::{
    agent::{Runtime, StartError},
    config::{Config, ConfigError},
    paths::{self, DataDir, PathError},
    resource::{self, Sample},
    storage::{Database, Migration, SCHEMA_VERSION, StorageError, Store},
};
use std::{
    env,
    fs::{self, OpenOptions},
    io,
    os::unix::fs::OpenOptionsExt,
    path::PathBuf,
    process::ExitCode,
    sync::Mutex,
    time::Duration,
};

fn probe() -> fn() -> Sample {
    if cfg!(debug_assertions) && env::var_os("REN_STEADY_RESOURCES").is_some() {
        || Sample {
            memory_total: Some(16 << 30),
            memory_available: Some(16 << 30),
            stall_some: None,
            stall_full: None,
            ..resource::sample()
        }
    } else {
        resource::sample
    }
}

#[derive(Debug, Parser)]
#[command(name = "rend", version = protocol::VERSION, about = "The Ren daemon")]
struct Args {
    /// Data directory [env: REN_DATA_DIR]
    #[arg(long)]
    data_dir: Option<PathBuf>,
    /// Config file [env: REN_CONFIG]
    #[arg(long)]
    config: Option<PathBuf>,
    /// Log to rend.log in the data directory instead of stderr
    #[arg(long)]
    log_file: bool,
}

#[derive(Debug, thiserror::Error)]
enum DaemonError {
    #[error(transparent)]
    Path(#[from] PathError),
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Storage(#[from] StorageError),
    #[error(transparent)]
    Start(#[from] StartError),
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
            Self::Io { .. } | Self::Start(_) => ErrorCategory::Execution,
        }
    }
}

/// Old logs are discarded rather than allowed to grow without bound.
const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;

fn main() -> ExitCode {
    let mut given = env::args_os().skip(1);
    if given.next().is_some_and(|first| first == "box-forward") {
        return forward::run(given.collect());
    }
    let args = Args::parse();
    if let Err(error) = init_logging(&args) {
        // No logger exists yet, so this is the only place the reason can go.
        eprintln!("rend: {error}");
        return ExitCode::from(error.category().exit_code());
    }
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(%error, "daemon stopped");
            ExitCode::from(error.category().exit_code())
        }
    }
}

fn init_logging(args: &Args) -> Result<(), DaemonError> {
    let builder = tracing_subscriber::fmt().with_ansi(false);
    if !args.log_file {
        builder.with_writer(io::stderr).init();
        return Ok(());
    }
    let directory = DataDir::resolve(args.data_dir.clone(), |name| env::var_os(name))?;
    directory.ensure()?;
    let path = directory.log_path();
    let large = fs::metadata(&path).is_ok_and(|m| m.len() > MAX_LOG_BYTES);
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!large)
        .truncate(large)
        .mode(0o600)
        .open(path)
        .map_err(|source| DaemonError::Io {
            action: "open the log file",
            source,
        })?;
    builder.with_writer(Mutex::new(file)).init();
    Ok(())
}

fn run(args: Args) -> Result<(), DaemonError> {
    let env = |name: &str| env::var_os(name);
    // Validated before taking ownership so a bad config changes nothing on disk.
    let config = Config::load(&paths::config_path(args.config, env)?)?;
    let patience = config.and_then(|config| config.wait_for_busy());

    let lock = DataDir::resolve(args.data_dir, env)?.lock()?;
    let (database, migration) = Database::open(&lock)?;
    match migration {
        Migration::Initialized { to } => tracing::info!(schema = to, "initialized new database"),
        Migration::Upgraded { from, to } => tracing::info!(from, to, "upgraded database"),
        Migration::Current { version } => tracing::debug!(schema = version, "database is current"),
    }

    let status = DaemonStatus {
        daemon_version: env!("CARGO_PKG_VERSION").to_owned(),
        revision: protocol::REVISION.to_owned(),
        revision_time: protocol::revision_time(),
        unfinished: 0,
        pid: std::process::id(),
        schema_version: SCHEMA_VERSION,
    };
    let socket = server::Socket::bind(&lock)?;
    // The daemon mostly waits; threads per core would only cost memory on large machines.
    let async_runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(8)
        .enable_all()
        .build()
        .map_err(|source| DaemonError::Io {
            action: "start the async runtime",
            source,
        })?;

    let served = async_runtime.block_on(async {
        let store = Store::spawn(database).map_err(|source| DaemonError::Io {
            action: "start the storage thread",
            source,
        })?;
        let record = |kind| store.call(move |db| db.write(|tx| tx.event(kind)));
        record(EventKind::DaemonStarted).await?;
        // Data directory paths are compared against canonical workspace roots.
        let data_dir =
            fs::canonicalize(lock.directory().path()).map_err(|source| DaemonError::Io {
                action: "resolve the data directory",
                source,
            })?;
        let runtime = Runtime::start_sampled(store.clone(), data_dir, probe()).await?;
        if let Some(patience) = patience {
            runtime.gives_up_on_busy_models_after(patience);
        }
        server::serve(
            &socket,
            lock.directory().path().join("rend.lock"),
            status,
            runtime,
        )
        .await?;
        record(EventKind::DaemonStopped).await?;
        Ok(())
    });
    async_runtime.shutdown_timeout(Duration::from_secs(5));
    served
}
