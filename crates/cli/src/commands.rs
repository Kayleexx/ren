//! Noninteractive behaviour of each command.

use crate::{
    Cli, Command, Outcome, TeamCommand,
    client::{Client, ClientError, expect_reply, new_request_id},
    control, doctor, memory, output, settings, tui,
};
use clap::CommandFactory;
use protocol::{
    AgentName, Budget, Decision, ErrorBody, ErrorKind, ObjectiveAction, Preset, Purpose, Request,
    RunId, TaskText, ToolStatus, Update, WorkspaceView, state::RunState,
};
use runtime::paths::{self, DataDir};
use std::io::{self, BufRead, IsTerminal, Write};

pub(crate) struct Context {
    pub client: Client,
    pub cli: Cli,
}

impl Context {
    /// Whether a person can answer questions.
    pub(crate) fn interactive(&self) -> bool {
        !self.cli.json && io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    /// The directory used to pick a workspace, and whether the user named it.
    pub(crate) fn directory(&self) -> Result<(std::path::PathBuf, bool), ClientError> {
        let explicit = self.cli.workspace.is_some();
        let directory = match &self.cli.workspace {
            Some(path) => path.clone(),
            None => std::env::current_dir()?,
        };
        Ok((std::fs::canonicalize(directory)?, explicit))
    }

    pub(crate) async fn resolve(&self) -> Result<WorkspaceView, ClientError> {
        let (directory, explicit) = self.directory()?;
        let request = Request::Resolve {
            directory,
            explicit,
        };
        expect_reply!(self.client.call(request).await, Workspace)
    }

    /// The workspace, running first-time setup if a person is present to answer it.
    pub(crate) async fn workspace(&self) -> Result<WorkspaceView, ClientError> {
        match self.resolve().await {
            Err(ClientError::Refused(body)) if body.kind == ErrorKind::NotSetUp => {
                if self.interactive() {
                    tui::run(self, tui::Start::SetupOnly).await?;
                    return self.resolve().await;
                }
                Err(ClientError::Refused(ErrorBody {
                    kind: body.kind,
                    message: format!(
                        "{}. Run `ren` in a terminal, or `ren settings --model <name>`",
                        body.message
                    ),
                }))
            }
            other => other,
        }
    }
}

pub(crate) fn usage(message: impl ToString) -> ClientError {
    ClientError::Refused(ErrorBody {
        kind: ErrorKind::InvalidInput,
        message: message.to_string(),
    })
}

pub(crate) async fn dispatch(cli: Cli) -> u8 {
    let machine = cli.json;
    if matches!(cli.command, Some(Command::Doctor)) {
        return doctor::run(cli.data_dir, cli.config).await;
    }
    match run(cli).await {
        Ok(code) => code,
        Err(error) => output::error(machine, &error),
    }
}

async fn run(cli: Cli) -> Result<u8, ClientError> {
    if let Some(Command::Serve { .. } | Command::Pet { .. }) = cli.command {
        return Err(usage("this command is not available yet"));
    }
    if let Some(Command::Completions { shell }) = cli.command {
        let mut script = Vec::new();
        clap_complete::generate(shell, &mut Cli::command(), "ren", &mut script);
        return match std::io::Write::write_all(&mut std::io::stdout(), &script) {
            Ok(()) => Ok(0),
            Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(0),
            Err(error) => Err(usage(format!("cannot write the script: {error}"))),
        };
    }

    let env = |name: &str| std::env::var_os(name);
    let directory = DataDir::resolve(cli.data_dir.clone(), env)?;
    let location = paths::config_path(cli.config.clone(), env)?;
    let client = Client::new(directory, location.explicit.then_some(location.path));
    let mut context = Context { client, cli };
    let command = context.cli.command.take();

    // Handled before anything would start a daemon.
    if matches!(command, Some(Command::Shutdown)) {
        let stopped = context.client.shutdown().await?;
        if context.cli.json {
            output::json("unfinished", &stopped);
        } else {
            match stopped {
                None => println!("the daemon is not running"),
                Some(0) => println!("daemon stopped"),
                Some(n) => println!("daemon stopped; {n} unfinished task(s) resume next time"),
            }
        }
        return Ok(0);
    }

    // Commands that only make sense with a person fail before starting anything.
    let needs_terminal = match &command {
        None | Some(Command::Open { .. }) => true,
        Some(Command::New { name, .. }) => name.is_none(),
        _ => false,
    };
    if needs_terminal && !context.interactive() {
        return Err(usage(match command {
            Some(Command::New { .. }) => "usage: ren new <name> <purpose>",
            _ => "this needs a terminal; use `ren run <agent> <task>` in scripts",
        }));
    }
    context.client.ensure_daemon().await?;

    match command {
        None => tui::run(&context, tui::Start::Work(None)).await?,
        Some(Command::Open { agent }) => {
            let agent = named(&agent)?;
            tui::run(&context, tui::Start::Work(Some(agent))).await?;
        }
        Some(Command::Memory { command: None }) if context.interactive() => {
            tui::run(&context, tui::Start::Memory).await?;
        }
        Some(Command::Memory { command }) => memory::run(&context, command).await?,
        Some(Command::New { name: None, .. }) => {
            tui::run(&context, tui::Start::NewAgent).await?;
        }
        Some(Command::New {
            name: Some(name),
            purpose,
        }) => create(&context, name, purpose.join(" ")).await?,
        Some(Command::Team { command: None }) if context.interactive() => {
            tui::run(&context, tui::Start::Team).await?;
        }
        Some(Command::Team {
            command: None | Some(TeamCommand::List),
        }) => team(&context).await?,
        Some(Command::Work) => work(&context).await?,
        Some(Command::Settings(arguments)) => settings::run(&context, arguments).await?,
        Some(Command::Run {
            agent,
            task,
            detach,
            goal,
        }) => {
            let budget = goal.budget(&context).await?;
            return submit(&context, &agent, None, task.join(" "), detach, budget).await;
        }
        Some(Command::Objective { run, action }) => {
            return objective(&context, &run, action).await;
        }
        Some(Command::Continue { run: None, detach }) => {
            return submit(&context, "main", None, "continue".to_owned(), detach, None).await;
        }
        Some(Command::Continue {
            run: Some(run),
            detach,
        }) => {
            let run = crate::control::run_id(&run)?;
            let reply = context.client.call(Request::Continue { run }).await;
            let run = expect_reply!(reply, Accepted)?;
            if detach {
                println!("{run}");
                return Ok(0);
            }
            return follow(&context, run).await;
        }
        Some(Command::Ask {
            helper,
            task,
            from,
            detach,
        }) => {
            return submit(&context, &from, Some(&helper), task.join(" "), detach, None).await;
        }
        Some(Command::Resume { run }) => return control::resume(&context, run).await,
        Some(Command::Stop { run }) => control::stop(&context, run).await?,
        Some(Command::Inspect {
            run,
            context: lens,
            call,
        }) => {
            if lens {
                control::lens(&context, run, call).await?
            } else {
                control::inspect(&context, run).await?
            }
        }
        Some(Command::Approve { question, always }) => {
            let decision = if always {
                Decision::AllowAlways
            } else {
                Decision::AllowOnce
            };
            control::decide(&context, question, decision).await?;
        }
        Some(Command::Deny { question }) => {
            control::decide(&context, question, Decision::Deny).await?;
        }
        Some(Command::Resolve { question, outcome }) => {
            let decision = match outcome {
                Outcome::Happened => Decision::Happened,
                Outcome::DidNotHappen => Decision::DidNotHappen,
            };
            control::decide(&context, question, decision).await?;
        }
        Some(Command::Permissions {
            agent,
            tool,
            permission,
        }) => control::permissions(&context, agent, tool.zip(permission)).await?,
        // Handled above.
        Some(
            Command::Doctor
            | Command::Serve { .. }
            | Command::Shutdown
            | Command::Completions { .. }
            | Command::Pet { .. },
        ) => {
            return Err(usage("this command is not available yet"));
        }
    }
    Ok(0)
}

async fn create(context: &Context, name: String, purpose: String) -> Result<(), ClientError> {
    let name = AgentName::try_from(name).map_err(usage)?;
    let purpose = Purpose::try_from(purpose).map_err(usage)?;
    let workspace = context.workspace().await?;
    let request = Request::CreateAgent {
        workspace: workspace.id,
        name,
        purpose,
        avatar: None,
    };
    let agent = expect_reply!(context.client.call(request).await, Agent)?;
    if context.cli.json {
        output::json("agent", &agent);
    } else {
        println!(
            "created @{} (workspace model · read-only access)",
            agent.name
        );
    }
    Ok(())
}

async fn team(context: &Context) -> Result<(), ClientError> {
    let workspace = context.workspace().await?;
    let request = Request::ListAgents {
        workspace: workspace.id,
    };
    let agents = expect_reply!(context.client.call(request).await, Agents)?;
    if context.cli.json {
        output::json("agents", &agents);
        return Ok(());
    }
    for agent in agents {
        println!(
            "@{:<12} {:<8} {}",
            agent.name,
            agent.status.as_str(),
            output::line(&agent.purpose, 60)
        );
    }
    Ok(())
}

async fn work(context: &Context) -> Result<(), ClientError> {
    let workspace = context.workspace().await?;
    let request = Request::ListRuns {
        workspace: workspace.id,
        limit: 20,
    };
    let runs = expect_reply!(context.client.call(request).await, Runs)?;
    if context.cli.json {
        output::json("runs", &runs);
    } else if runs.is_empty() {
        println!("no tasks yet");
    } else {
        for run in runs {
            println!("{}", output::run_line(&run));
        }
    }
    Ok(())
}

/// Offers to create an agent that does not exist. A typo never creates one by itself.
async fn offer_agent(
    context: &Context,
    workspace: &WorkspaceView,
    name: &AgentName,
) -> Result<(), ClientError> {
    let request = Request::ListAgents {
        workspace: workspace.id,
    };
    let agents = expect_reply!(context.client.call(request).await, Agents)?;
    if agents
        .iter()
        .any(|a| a.name.as_str().eq_ignore_ascii_case(name.as_str()))
    {
        return Ok(());
    }
    let suggestion = format!("no agent named `{name}`; create it with `ren new {name} <purpose>`");
    if !context.interactive() {
        return Err(ClientError::Refused(ErrorBody {
            kind: ErrorKind::UnknownAgent,
            message: suggestion,
        }));
    }
    eprint!("No agent named `{name}`. Purpose to create it (empty cancels): ");
    io::stderr().flush()?;
    let mut purpose = String::new();
    io::stdin().lock().read_line(&mut purpose)?;
    if purpose.trim().is_empty() {
        return Err(usage(suggestion));
    }
    create(context, name.to_string(), purpose.trim().to_owned()).await
}

fn named(agent: &str) -> Result<AgentName, ClientError> {
    let name = agent.strip_prefix('@').unwrap_or(agent);
    AgentName::try_from(name.to_owned()).map_err(usage)
}

#[derive(Debug, clap::Args)]
pub(crate) struct GoalArgs {
    #[arg(
        long,
        help = "Work on it as an objective: keep going until done, within a budget"
    )]
    goal: bool,
    #[arg(
        long,
        requires = "goal",
        value_enum,
        default_value = "standard",
        help = "Budget preset"
    )]
    budget: PresetArg,
    #[arg(long, requires = "goal", help = "Most tokens, instead of the preset's")]
    tokens: Option<u64>,
    #[arg(
        long,
        requires = "goal",
        help = "Most model calls, instead of the preset's"
    )]
    calls: Option<u64>,
    #[arg(
        long,
        requires = "goal",
        help = "Most minutes of working time, instead of the preset's"
    )]
    minutes: Option<u64>,
    #[arg(
        long,
        requires = "goal",
        help = "Helpers working at once, instead of the preset's"
    )]
    helpers: Option<u32>,
    #[arg(
        long,
        requires = "goal",
        help = "Stop after this many minutes, waiting included"
    )]
    deadline: Option<u64>,
    #[arg(
        long,
        requires = "goal",
        help = "Have another agent check the result before it finishes (uses the same budget)"
    )]
    review: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum PresetArg {
    Quick,
    Standard,
    Large,
}

impl GoalArgs {
    async fn budget(&self, context: &Context) -> Result<Option<Budget>, ClientError> {
        if !self.goal {
            return Ok(None);
        }
        let preset = match self.budget {
            PresetArg::Quick => Preset::Quick,
            PresetArg::Standard => Preset::Standard,
            PresetArg::Large => Preset::Large,
        };
        let workspace = context.workspace().await?;
        let mut budget = preset.budget(&workspace.model);
        budget.tokens = self.tokens.unwrap_or(budget.tokens);
        budget.calls = self.calls.or(budget.calls);
        budget.active_secs = self.minutes.map_or(budget.active_secs, |m| m * 60);
        budget.helpers = self.helpers.unwrap_or(budget.helpers);
        budget.review = self.review;
        budget.deadline = self.deadline.map(|minutes| {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as i64);
            protocol::Timestamp(now + (minutes * 60_000) as i64)
        });
        budget.validate().map_err(usage)?;
        Ok(Some(budget))
    }
}

#[derive(Debug, clap::Subcommand)]
pub(crate) enum ObjectiveCommand {
    #[command(about = "Show its goal, requirements, helpers and budget")]
    Show,
    #[command(about = "Stop at the next step; nothing is lost")]
    Pause,
    #[command(about = "Carry on after a pause or a stall")]
    Resume,
    #[command(about = "Give it more budget; only you can")]
    Raise {
        #[arg(long)]
        tokens: Option<u64>,
        #[arg(long)]
        calls: Option<u64>,
        #[arg(long)]
        minutes: Option<u64>,
    },
    #[command(about = "Change what it works toward")]
    Revise { goal: Vec<String> },
    #[command(about = "Say the result is right")]
    Confirm,
}

async fn objective(
    context: &Context,
    run: &str,
    command: ObjectiveCommand,
) -> Result<u8, ClientError> {
    let run = crate::control::run_id(run)?;
    let current = expect_reply!(context.client.call(Request::Inspect { run }).await, Report)?
        .objective
        .ok_or_else(|| usage("that task is not an objective"))?;
    let action = match command {
        ObjectiveCommand::Show => None,
        ObjectiveCommand::Pause => Some(ObjectiveAction::Pause),
        ObjectiveCommand::Resume => Some(ObjectiveAction::Resume),
        ObjectiveCommand::Confirm => Some(ObjectiveAction::Confirm),
        ObjectiveCommand::Revise { goal } => Some(ObjectiveAction::Revise {
            goal: goal.join(" "),
        }),
        ObjectiveCommand::Raise {
            tokens,
            calls,
            minutes,
        } => {
            let mut budget = current.budget;
            budget.tokens = tokens.unwrap_or(budget.tokens.saturating_mul(2));
            budget.calls = calls.or(budget.calls.map(|c| c.saturating_mul(2)));
            budget.active_secs = minutes.map_or(budget.active_secs.saturating_mul(2), |m| m * 60);
            Some(ObjectiveAction::Raise { budget })
        }
    };
    let view = match action {
        None => current,
        Some(action) => *expect_reply!(
            context
                .client
                .call(Request::Objective { run, action })
                .await,
            Objective
        )?,
    };
    if context.cli.json {
        output::json("objective", &view);
    } else {
        for line in output::objective_lines(&view) {
            println!("{line}");
        }
    }
    Ok(0)
}

async fn submit(
    context: &Context,
    agent: &str,
    helper: Option<&str>,
    task: String,
    detach: bool,
    objective: Option<Budget>,
) -> Result<u8, ClientError> {
    let agent = named(agent)?;
    let helper = helper.map(named).transpose()?;
    let text = TaskText::try_from(task).map_err(usage)?;
    let workspace = context.workspace().await?;
    offer_agent(context, &workspace, &agent).await?;
    if let Some(helper) = &helper {
        offer_agent(context, &workspace, helper).await?;
    }
    if !context.cli.json {
        eprintln!(
            "@{agent} · {} · {}",
            output::line(&workspace.root.display().to_string(), 60),
            output::line(&workspace.model.describe(), 80)
        );
    }
    let request = match helper {
        Some(helper) => Request::Delegate {
            workspace: workspace.id,
            agent,
            helper,
            text,
        },
        None => Request::Submit {
            workspace: workspace.id,
            agent,
            text,
            objective,
        },
    };
    let id = new_request_id();
    let accepted = match context.client.call_as(id, request.clone()).await {
        // The acknowledgment may have been lost; the same id cannot create a second run.
        Err(ClientError::Io(_) | ClientError::Timeout | ClientError::Protocol(_)) => {
            context.client.ensure_daemon().await?;
            context.client.call_as(id, request).await
        }
        other => other,
    };
    let run = expect_reply!(accepted, Accepted)?;
    if detach {
        // Saved, not completed.
        if context.cli.json {
            output::json("accepted", &run);
        } else {
            println!("{run}");
        }
        return Ok(0);
    }
    follow(context, run).await
}

/// Prints a run until it finishes or needs an answer. Ctrl+C cancels it.
pub(crate) async fn follow(context: &Context, run: RunId) -> Result<u8, ClientError> {
    // A person sees the draft as it arrives; scripts only ever see the accepted result.
    let live = !context.cli.json && !context.cli.plain && io::stdout().is_terminal();
    let mut connection = context.client.follow(run).await?;
    let mut streamed = String::new();
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        let update = tokio::select! {
            update = connection.next_update() => update?,
            _ = interrupt.recv() => {
                let view = expect_reply!(context.client.call(Request::Cancel { run }).await, Run)?;
                eprintln!("\ntask {}", view.status.as_str());
                return Ok(130);
            }
        };
        match update {
            Update::Draft { text } if live => {
                if streamed.is_empty() {
                    eprintln!("— draft —");
                }
                print!("{}", output::clean(&text));
                io::stdout().flush()?;
                streamed.push_str(&text);
            }
            Update::Draft { .. } => {}
            Update::Waiting { reason } => {
                if let Some(reason) = reason
                    && !context.cli.json
                {
                    eprintln!("{}", output::line(&reason, 200));
                }
            }
            Update::DraftDiscarded { reason } => {
                if !context.cli.json {
                    eprintln!("\n(discarded: {})", output::line(&reason, 200));
                }
                streamed.clear();
            }
            Update::Tool { call, status } => {
                if !context.cli.json && status != ToolStatus::Started {
                    let mark = if status == ToolStatus::Succeeded {
                        "✓"
                    } else {
                        "✗"
                    };
                    if !streamed.is_empty() {
                        println!();
                        streamed.clear();
                    }
                    eprintln!("{mark} {}", output::line(&call, 100));
                }
            }
            Update::Blocked { reason } => {
                let questions = control::questions(context, run).await?;
                if context.cli.json {
                    output::json("blocked", &questions);
                } else {
                    eprintln!("\n{reason}; the task is saved");
                    for question in &questions {
                        eprintln!("{}", control::question(question));
                    }
                }
                // Nothing is approved by itself; the run waits until someone answers.
                return Ok(3);
            }
            Update::Finished { run } => {
                if context.cli.json {
                    output::json("run", &run);
                }
                return Ok(match run.status {
                    RunState::Completed => {
                        let result = run.result.unwrap_or_default();
                        if !context.cli.json {
                            if live && streamed == result {
                                println!();
                            } else {
                                println!("{}", output::clean(&result));
                            }
                            if live {
                                eprintln!("— accepted —");
                            }
                        }
                        0
                    }
                    RunState::Cancelled => {
                        eprintln!("\ntask cancelled");
                        130
                    }
                    RunState::Queued | RunState::Running | RunState::Waiting | RunState::Failed => {
                        let reason = run.error.unwrap_or_else(|| "task failed".to_owned());
                        eprintln!("\nfailed: {}", output::clean(&reason));
                        1
                    }
                });
            }
        }
    }
}
