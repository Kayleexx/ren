//! `ren`, the command-line client.

mod client;
mod doctor;

use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode};

#[derive(Debug, Parser)]
#[command(name = "ren", version, about = "A local-first, stateful agent runtime")]
#[command(arg_required_else_help = true)]
struct Cli {
    /// Data directory [env: REN_DATA_DIR]
    #[arg(long, global = true)]
    data_dir: Option<PathBuf>,
    /// Config file [env: REN_CONFIG]
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check the installation without changing anything
    Doctor,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match cli.command {
        Command::Doctor => doctor::run(cli.data_dir, cli.config),
    }
}
