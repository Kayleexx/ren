//! Noninteractive behaviour of each command.

use crate::{
    Cli, Command, Outcome,
    client::{Client, ClientError, expect_reply, missing, new_request_id, taken},
    control, doctor, memory, output, settings, tui,
};
use clap::CommandFactory;
use protocol::{
    AgentName, AgentView, Budget, Decision, Ending, ErrorBody, ErrorKind, ModelSettings,
    Permission, Purpose, Request, RunId, TaskText, ToolStatus, Update, WorkspaceView,
    state::RunState,
};
use runtime::{
    config::Config,
    paths::{self, DataDir},
};
use std::io::{self, BufRead, IsTerminal, Write};

pub(crate) struct Context {
    pub client: Client,
    pub cli: Cli,
    pub warning: Option<String>,
}

impl Context {
    /// Whether a person can answer questions.
    pub(crate) fn interactive(&self) -> bool {
        !self.cli.json && io::stdin().is_terminal() && io::stdout().is_terminal()
    }

    pub(crate) async fn ready(&self) -> Result<(), ClientError> {
        loop {
            let damage = match self.client.ensure_daemon().await {
                Err(ClientError::Damaged(damage)) if self.interactive() => damage,
                other => return other,
            };
            println!("Ren's saved data is damaged, so Ren cannot open it.");
            match &damage.copy {
                Some(copy) => {
                    println!("There is a good copy from {}.", taken(copy));
                    println!("{}", missing(&damage));
                    println!("Your project files stay as they are, and the damaged file is kept.");
                    print!("Bring that copy back? [y/N] ");
                }
                None => {
                    println!("There is no good copy to bring back.");
                    print!("Start fresh? Your project files stay as they are. [y/N] ");
                }
            }
            io::stdout().flush()?;
            let mut answer = String::new();
            io::stdin().lock().read_line(&mut answer)?;
            if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("Nothing was changed.");
                return Err(ClientError::Damaged(damage));
            }
            if let Some(restored) = self.client.restore(&damage)? {
                println!(
                    "Done. The damaged file is kept as {}",
                    restored.damaged.display()
                );
                for old in &restored.removed {
                    println!(
                        "Only the 3 newest damaged files are kept, so {} was removed.",
                        old.display()
                    );
                }
                if restored.stopped > 0 {
                    println!(
                        "{} unfinished task(s) from then are stopped; open one in /activity to continue it.",
                        restored.stopped
                    );
                }
            }
        }
    }

    pub(crate) fn directory(&self) -> Result<std::path::PathBuf, ClientError> {
        let directory = match &self.cli.workspace {
            Some(path) => path.clone(),
            None => std::env::current_dir()?,
        };
        std::fs::canonicalize(&directory)
            .map_err(|error| usage(format!("cannot open {}: {error}", directory.display())))
    }

    pub(crate) async fn resolve(&self) -> Result<WorkspaceView, ClientError> {
        let directory = self.directory()?;
        let request = Request::Resolve { directory };
        expect_reply!(self.client.call(request).await, Workspace).map(|view| *view)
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
                        "{}. Run `ren` there to use it, or `ren settings --model <name>`",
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
    let config = Config::load(&location).ok().flatten();
    let warning = config.and_then(|config| config.warning(&location));
    let client = Client::new(directory, location.explicit.then_some(location.path));
    let mut context = Context {
        client,
        cli,
        warning,
    };
    let command = context.cli.command.take();
    if command.is_some()
        && let Some(warning) = &context.warning
    {
        eprintln!("{warning}");
    }

    // Handled before anything would start a daemon.
    if matches!(command, Some(Command::Shutdown)) {
        let stopped = context.client.shutdown().await?;
        if context.cli.json {
            output::json("unfinished", &stopped);
        } else {
            match stopped {
                None => println!("Ren is not running in the background"),
                Some(0) => println!("Ren stopped"),
                Some(n) => println!("Ren stopped; {n} unfinished task(s) resume next time"),
            }
        }
        return Ok(0);
    }

    // Commands that only make sense with a person fail before starting anything.
    let needs_terminal = match &command {
        None => true,
        Some(Command::New { name, .. }) => name.is_none(),
        _ => false,
    };
    if needs_terminal && !context.interactive() {
        return Err(usage(match command {
            Some(Command::New { .. }) => "usage: ren new <name> <purpose>",
            _ => "this needs a terminal; use `ren run <agent> <task>` in scripts",
        }));
    }
    context.ready().await?;

    match command {
        None => {
            let agent = context.cli.open_on.as_deref().map(named).transpose()?;
            tui::run(&context, tui::Start::Work(agent)).await?;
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
        Some(Command::Team) if context.interactive() => {
            tui::run(&context, tui::Start::Team).await?;
        }
        Some(Command::Team) => team(&context).await?,
        Some(Command::Work) => work(&context).await?,
        Some(Command::Check {
            run: Some(run),
            keep,
            off,
            ..
        }) if keep || off => control::keep(&context, &run, keep).await?,
        Some(Command::Check { run, strict, .. }) => {
            return control::check(&context, run, strict).await;
        }
        Some(Command::Settings(arguments)) => settings::run(&context, arguments).await?,
        Some(Command::Run {
            agent,
            task,
            detach,
            now,
            goal,
        }) => {
            let budget = goal.budget(&context).await?;
            return submit(&context, &agent, None, task.join(" "), detach, budget, now).await;
        }
        Some(Command::Goal { run, action }) => {
            return crate::objective::run(&context, &run, action).await;
        }
        Some(Command::Continue { run, detach }) => return carry_on(&context, run, detach).await,
        Some(Command::Ask {
            helper,
            task,
            from,
            detach,
        }) => {
            return submit(
                &context,
                &from,
                Some(&helper),
                task.join(" "),
                detach,
                None,
                false,
            )
            .await;
        }
        Some(Command::Apply {
            run,
            keep_mine,
            partial,
        }) => {
            return control::apply(&context, run, keep_mine, partial).await;
        }
        Some(Command::Discard { run }) => control::discard(&context, run).await?,
        Some(Command::Stop { run }) => control::stop(&context, run).await?,
        Some(Command::Inspect {
            run,
            context: lens,
            call,
            markdown,
            quotes,
        }) => {
            if lens {
                control::lens(&context, run, call).await?
            } else if markdown {
                control::exported(&context, run, quotes).await?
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
        Some(Command::Doctor | Command::Shutdown | Command::Completions { .. }) => {
            return Err(usage("this command is not available yet"));
        }
    }
    Ok(0)
}

async fn carry_on(context: &Context, run: Option<String>, detach: bool) -> Result<u8, ClientError> {
    let mut watching = false;
    let run = match run {
        Some(text) => {
            let run = control::run_id(&text)?;
            let report =
                expect_reply!(context.client.call(Request::Inspect { run }).await, Report)?;
            if report.run.continuable() {
                let reply = context.client.call(Request::Continue { run }).await;
                expect_reply!(reply, Accepted)?
            } else {
                watching = true;
                run
            }
        }
        None => match control::latest_unfinished(context).await? {
            Some(run) => {
                watching = true;
                run
            }
            None => {
                let task = "continue".to_owned();
                return submit(context, "main", None, task, detach, None, false).await;
            }
        },
    };
    if detach {
        println!("{run}");
        return Ok(0);
    }
    follow(context, run, watching).await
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
            "created @{} (workspace model · asks before it changes files)",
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
        if let Some(own) = &agent.model {
            println!("{:<14}{}", "", own.settings.describe());
        }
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
) -> Result<ModelSettings, ClientError> {
    let request = Request::ListAgents {
        workspace: workspace.id,
    };
    let agents = expect_reply!(context.client.call(request).await, Agents)?;
    let found = agents
        .into_iter()
        .find(|a| a.name.as_str().eq_ignore_ascii_case(name.as_str()));
    if let Some(agent) = found {
        let own = agent.model.map(|own| own.settings);
        return Ok(own.unwrap_or_else(|| workspace.model.clone()));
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
    create(context, name.to_string(), purpose.trim().to_owned()).await?;
    Ok(workspace.model.clone())
}

fn named(agent: &str) -> Result<AgentName, ClientError> {
    let name = agent.strip_prefix('@').unwrap_or(agent);
    AgentName::try_from(name.to_owned()).map_err(usage)
}

fn warn_of_key(context: &Context, task: &str) -> Result<(), ClientError> {
    if !runtime::tool::holds_key(task) {
        return Ok(());
    }
    eprint!(
        "This looks like a key or password. If it is sent, it goes to the model and stays in this \
         task's history until you delete the task. "
    );
    if !context.interactive() {
        eprintln!();
        return Ok(());
    }
    eprint!("Send it anyway? [y/N] ");
    io::stderr().flush()?;
    let mut answer = String::new();
    io::stdin().lock().read_line(&mut answer)?;
    match answer.trim().eq_ignore_ascii_case("y") {
        true => Ok(()),
        false => Err(usage("nothing was sent")),
    }
}

async fn warn_of_writes(
    context: &Context,
    workspace: &WorkspaceView,
    agent: &AgentName,
) -> Result<(), ClientError> {
    let request = Request::ListAgents {
        workspace: workspace.id,
    };
    let agents = expect_reply!(context.client.call(request).await, Agents)?;
    let direct = |a: &AgentView| a.name == *agent && a.edits == Permission::Allow;
    if agents.iter().any(direct) {
        eprintln!("@{agent} is set to write its changes into this project without review");
    }
    Ok(())
}

async fn submit(
    context: &Context,
    agent: &str,
    helper: Option<&str>,
    task: String,
    detach: bool,
    objective: Option<Budget>,
    now: bool,
) -> Result<u8, ClientError> {
    let agent = named(agent)?;
    let helper = helper.map(named).transpose()?;
    warn_of_key(context, &task)?;
    let text = TaskText::try_from(task).map_err(usage)?;
    let workspace = context.workspace().await?;
    let mut model = offer_agent(context, &workspace, &agent).await?;
    if let Some(helper) = &helper {
        model = offer_agent(context, &workspace, helper).await?;
    }
    if !context.cli.json {
        eprintln!(
            "@{agent} · {} · {}",
            output::line(&workspace.root.display().to_string(), 60),
            output::line(&model.describe(), 80)
        );
    }
    warn_of_writes(context, &workspace, &agent).await?;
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
            now,
        },
    };
    let id = new_request_id();
    let accepted = match context.client.call_as(id, request.clone()).await {
        // The acknowledgment may have been lost; the same id cannot create a second run.
        Err(ClientError::Io(_) | ClientError::Timeout | ClientError::Protocol(_)) => {
            context.ready().await?;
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
    follow(context, run, false).await
}

pub(crate) async fn follow(
    context: &Context,
    run: RunId,
    watching: bool,
) -> Result<u8, ClientError> {
    // A person sees the draft as it arrives; scripts only ever see the accepted result.
    let live = !context.cli.json && !context.cli.plain && io::stdout().is_terminal();
    let mut connection = context.client.follow(run).await?;
    let mut streamed = String::new();
    let mut discarded: Option<String> = None;
    let (mut gave_up, mut waited) = (None, None);
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
    loop {
        let update = tokio::select! {
            update = connection.next_update() => update?,
            _ = interrupt.recv() => {
                if watching {
                    eprintln!("\nstopped watching; the task goes on. `ren stop {run}` stops it");
                    return Ok(130);
                }
                let view = expect_reply!(context.client.call(Request::Cancel { run }).await, Run)?;
                eprintln!("\ntask {}", view.status.as_str());
                return Ok(130);
            }
        };
        let why_again = match &update {
            Update::Waiting { .. } => None,
            Update::Finished { run } if run.status == RunState::Failed => None,
            _ => discarded.take(),
        };
        if let Some(reason) = why_again
            && gave_up.as_ref() != Some(&reason)
        {
            gave_up = Some(reason.clone());
            eprintln!("\n(discarded: {})", output::line(&reason, 200));
        }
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
                    && waited.as_ref() != Some(&reason)
                {
                    waited = Some(reason.clone());
                    eprintln!("{}", output::line(&reason, 200));
                }
            }
            Update::DraftDiscarded { reason } => {
                discarded = (!context.cli.json).then_some(reason);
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
                        eprintln!("{}", control::question(context, question).await?);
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
                        let ending = run.ending();
                        let result = run.result.clone().unwrap_or_default();
                        if !context.cli.json {
                            if live && streamed == result {
                                println!();
                            } else {
                                println!("{}", output::clean(&result));
                            }
                            if live {
                                eprintln!("— accepted —");
                            }
                            eprintln!("{}", output::clean(&run.ran_line()));
                            if run.draft == Some(protocol::DraftState::Open) {
                                eprintln!(
                                    "not in your files yet: {}\n`ren apply {}` writes them, \
                                     `ren discard {}` drops them",
                                    output::clean(&run.files.join(", ")),
                                    run.id,
                                    run.id
                                );
                            }
                            if let Some(verdict) = run.verdict() {
                                eprintln!("{}", output::clean(&verdict));
                            }
                            for case in run.check.iter().flat_map(|check| &check.cases) {
                                eprintln!("tried {}", output::clean(case));
                            }
                            if let Some(check) = &run.check
                                && !check.tests_changed.is_empty()
                            {
                                let names = check.tests_changed.join(", ");
                                eprintln!(
                                    "read these, they change how it is tested: {}",
                                    output::clean(&names)
                                );
                            }
                            if run.cut {
                                eprintln!(
                                    "cut short by the budget, so this may be partial; go on \
                                     with `ren run {} continue`",
                                    run.agent
                                );
                            }
                            if !run.missing.is_empty() {
                                eprintln!(
                                    "not done: {}",
                                    output::line(&run.missing.join("; "), 400)
                                );
                            } else if run.unmet || run.unshown {
                                let what = if run.unmet { "done" } else { "checked" };
                                eprintln!(
                                    "not all of the goal was {what}; `ren goal {} show` lists it",
                                    run.id
                                );
                            }
                        }
                        u8::from(
                            run.unshown
                                || matches!(ending, Some(Ending::Stuck | Ending::NotWorking)),
                        )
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
