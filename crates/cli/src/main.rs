//! `ren`, the command-line client and terminal workspace.

macro_rules! println {
    () => {
        crate::output::emit(format_args!("\n"))
    };
    ($($text:tt)*) => {
        crate::output::emit(format_args!("{}\n", format_args!($($text)*)))
    };
}

macro_rules! print {
    ($($text:tt)*) => {
        crate::output::emit(format_args!($($text)*))
    };
}

mod client;
mod commands;
mod control;
mod doctor;
mod grammar;
mod memory;
mod objective;
mod output;
mod settings;
mod tui;
mod when;

use clap::{Parser, Subcommand};
use std::{path::PathBuf, process::ExitCode};

#[derive(Debug, Parser)]
#[command(
    name = "ren",
    version = protocol::VERSION,
    about = "A local-first, stateful agent runtime"
)]
#[command(
    after_help = "Shorthand:\n  ren \"task\"          send a task to @main\n  \
    ren @name \"task\"    send a task to a named agent\n  \
    ren @name           open the workspace on that agent\n  \
    ren -- memory       send a reserved word as a task\n\n\
    With no arguments, ren opens the workspace.\n\n\
    Examples:\n  ren new sora \"Review Rust code\"\n  \
    ren @sora \"explain @src/main.rs#1-40\"\n  \
    ren ask @sora \"check the tests\"\n  \
    ren run main \"summarise the readme\" --detach --json\n  \
    ren inspect <task> --context\n\n\
    Exit codes: 0 done, 1 failed, 2 usage, 3 needs an answer, 4 no daemon, 130 interrupted."
)]
pub(crate) struct Cli {
    /// Data directory [env: REN_DATA_DIR]
    #[arg(long, global = true)]
    pub data_dir: Option<PathBuf>,
    /// Config file [env: REN_CONFIG]
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,
    /// Workspace directory instead of the current one
    #[arg(long, global = true)]
    pub workspace: Option<PathBuf>,
    /// One versioned JSON result or error on stdout
    #[arg(long, global = true)]
    pub json: bool,
    /// Plain text without live draft output
    #[arg(long, global = true)]
    pub plain: bool,
    #[arg(help = "Never use colour (NO_COLOR works too)", long, global = true)]
    pub no_color: bool,
    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Send a task to an agent and wait for the accepted result
    Run {
        #[arg(help = "Agent name, such as main")]
        agent: String,
        #[arg(
            help = "What to do; write @path or @path#10-40 to attach a file",
            required = true
        )]
        task: Vec<String>,
        /// Return the task id once it is saved, without waiting for it
        #[arg(long)]
        detach: bool,
        /// Answer at the current task's next step instead of after it
        #[arg(long)]
        now: bool,
        #[command(flatten)]
        goal: objective::GoalArgs,
    },
    #[command(about = "Pause, resume, raise the budget of, revise or confirm an objective")]
    Objective {
        #[arg(help = "Task id from `ren work`")]
        run: String,
        #[command(subcommand)]
        action: objective::ObjectiveCommand,
    },
    #[command(about = "Continue a failed or stopped task, keeping what it already did")]
    Continue {
        #[arg(help = "Task id from `ren work`; without one, the latest unfinished task")]
        run: Option<String>,
        #[arg(long, help = "Return the new task id once it is saved")]
        detach: bool,
    },
    /// Create an agent from a name and a purpose
    New {
        name: Option<String>,
        purpose: Vec<String>,
    },
    /// Show the agents in this workspace
    Team {
        #[command(subcommand)]
        command: Option<TeamCommand>,
    },
    /// List recent tasks
    Work,
    #[command(about = "Keep a finished result checked against what it read")]
    Keep {
        #[arg(help = "Task id from `ren work`")]
        run: String,
        #[arg(long, help = "Stop checking it")]
        off: bool,
    },
    #[command(
        about = "Compare kept results with the files now, without a model; exit 3 if one broke"
    )]
    Check {
        #[arg(help = "One kept task; without it, all of them")]
        run: Option<String>,
    },
    #[command(about = "Hand a task to another agent; its report returns to your conversation")]
    Ask {
        #[arg(help = "Agent that does the work, such as sora")]
        helper: String,
        #[arg(help = "What it should do", required = true)]
        task: Vec<String>,
        #[arg(
            help = "Agent whose conversation receives the report",
            long,
            default_value = "main"
        )]
        from: String,
        #[arg(help = "Return the task id once it is saved, without waiting", long)]
        detach: bool,
    },
    /// Open the workspace on one agent
    Open { agent: String },
    /// Choose the model and workspace
    Settings(settings::Args),
    /// Check the installation without changing anything
    Doctor,
    /// What agents remember: browse, add, correct and forget
    Memory {
        #[command(subcommand)]
        command: Option<memory::MemoryCommand>,
    },
    /// Attach to an unfinished task
    Resume {
        #[arg(help = "Task id from `ren work`")]
        run: Option<String>,
    },
    /// Cancel a task and anything it delegated
    Stop {
        #[arg(help = "Task id from `ren work`")]
        run: String,
    },
    /// Show what a task did and what it is waiting for
    Inspect {
        #[arg(help = "Task id from `ren work`")]
        run: String,
        #[arg(long, help = "What the model was given, instead of what the task did")]
        context: bool,
        #[arg(
            long,
            requires = "context",
            help = "Which model call, counting from 1 [default: the latest]"
        )]
        call: Option<u32>,
    },
    /// Allow an action an agent asked for
    Approve {
        question: String,
        /// Also stop asking about this tool for this agent
        #[arg(long)]
        always: bool,
    },
    /// Refuse an action an agent asked for
    Deny { question: String },
    /// Say what became of an action whose outcome is unknown
    Resolve { question: String, outcome: Outcome },
    /// Show or change what an agent may do
    Permissions {
        agent: String,
        #[arg(requires = "permission")]
        tool: Option<String>,
        /// allow, ask or deny
        permission: Option<String>,
    },
    #[command(hide = true)]
    Serve { rest: Vec<String> },
    /// Stop the background daemon; unfinished tasks resume next time
    Shutdown,
    #[command(about = "Print a shell completion script")]
    Completions { shell: clap_complete::Shell },
    #[command(hide = true)]
    Pet { rest: Vec<String> },
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum Outcome {
    Happened,
    DidNotHappen,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TeamCommand {
    List,
}

fn main() -> ExitCode {
    let arguments = match grammar::rewrite(std::env::args_os().collect()) {
        Ok(arguments) => arguments,
        Err(message) => {
            eprintln!("error: {message}\n\nRun `ren --help` for usage.");
            return ExitCode::from(2);
        }
    };
    let cli = Cli::parse_from(arguments);
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("error: cannot start: {error}");
            return ExitCode::FAILURE;
        }
    };
    ExitCode::from(runtime.block_on(commands::dispatch(cli)))
}
