//! `ren settings`: choose a model for a workspace without the terminal UI.

use crate::{
    client::{ClientError, expect_reply},
    commands::Context,
    output, tui,
};
use protocol::{
    AgentName, Endpoint, EnvVarName, ErrorBody, ErrorKind, LocalServer, ModelName, ModelSettings,
    OwnModel, Request, ServerKind,
};
use std::path::PathBuf;

#[derive(Debug, clap::Args)]
pub(crate) struct Args {
    #[arg(
        help = "Let agents search the web: `tavily`, a SearXNG address, or `off`",
        long,
        value_name = "SERVICE"
    )]
    search: Option<String>,
    #[arg(
        long,
        value_name = "COMMAND",
        help = "Run this to check a task that changed files, or `off`; `name: command` adds one \
                that must also pass. It runs in a sandbox with no network and cannot change the \
                project"
    )]
    test: Option<String>,
    #[arg(
        long,
        hide = true,
        help = "List running local model servers and their models"
    )]
    discover: bool,
    /// Model name, as the server lists it
    #[arg(long)]
    model: Option<String>,
    /// OpenAI-compatible base URL; found automatically for installed local models
    #[arg(long, requires = "model")]
    endpoint: Option<String>,
    /// Environment variable holding the API key (remote servers)
    #[arg(long, requires = "model")]
    api_key_env: Option<String>,
    #[arg(
        long,
        hide = true,
        conflicts_with = "model",
        help = "Scripted mock model for offline demos"
    )]
    script: Option<PathBuf>,
    #[arg(
        long,
        requires = "model",
        help = "Tokens of context the model can hold"
    )]
    context_tokens: Option<u32>,
    #[arg(
        long,
        requires = "model",
        help = "Longest reply to ask the model for, in tokens"
    )]
    max_output_tokens: Option<u32>,
    #[arg(
        long,
        hide = true,
        requires = "model",
        help = "Seconds a local server should keep the model loaded"
    )]
    keep_alive: Option<u32>,
    #[arg(
        long,
        hide = true,
        requires = "model",
        help = "The server cannot use tools"
    )]
    no_tools: bool,
    #[arg(long, hide = true, requires = "model")]
    no_stream: bool,
    #[arg(
        long,
        help = "Give this agent its own model instead of the workspace's",
        conflicts_with = "default"
    )]
    agent: Option<String>,
    #[arg(
        long,
        requires = "agent",
        conflicts_with_all = ["model", "script"],
        help = "Make the agent use the workspace model again"
    )]
    inherit: bool,
    #[arg(
        long,
        hide = true,
        requires = "agent",
        help = "Let tasks and reports pass between this agent's model server and others"
    )]
    takes_outside_work: bool,
    #[arg(
        long,
        help = "Offer this folder's model when you open Ren in a new folder"
    )]
    default: bool,
    /// Save without contacting the model server
    #[arg(long)]
    no_verify: bool,
}

fn invalid(message: impl ToString) -> ClientError {
    ClientError::Refused(ErrorBody {
        kind: ErrorKind::InvalidInput,
        message: message.to_string(),
    })
}

pub(crate) async fn run(context: &Context, args: Args) -> Result<(), ClientError> {
    if args.discover {
        return discover(context).await;
    }
    if let Some(service) = &args.search {
        let service = (service != "off").then(|| service.clone());
        let request = Request::SetWebSearch { service };
        context.client.call(request).await?;
        println!("web search saved");
        return Ok(());
    }
    let directory = context.directory()?;
    if let Some(command) = &args.test {
        let workspace = context.resolve().await?.id;
        let command = (command != "off").then(|| command.clone());
        let saved = if command.is_some() { "saved" } else { "off" };
        let request = Request::SetTestCommand { workspace, command };
        context.client.call(request).await?;
        println!("test check {saved}");
        return Ok(());
    }
    if args.inherit {
        return own_model(context, &args, None).await;
    }
    let model = match requested(context, &args).await? {
        Some(model) => model,
        None if context.interactive() => {
            return tui::run(context, tui::Start::Setup).await;
        }
        None => {
            let workspace = context.resolve().await?;
            if context.cli.json {
                output::json("workspace", &workspace);
            } else {
                println!("workspace  {}", workspace.root.display());
                println!("model      {}", workspace.model.describe());
                println!("access     inside this folder only");
                let test = workspace.test.as_deref().unwrap_or("off");
                println!("test check {}", output::clean(test));
                for named in &workspace.also {
                    println!("also       {}", output::clean(named));
                }
            }
            return Ok(());
        }
    };
    let model = if args.no_verify {
        model
    } else {
        let probed = context.client.call(Request::Probe { model }).await;
        let report = expect_reply!(probed, Probed).inspect_err(|_| {
            eprintln!("nothing was saved; --no-verify saves it without checking the model");
        })?;
        for finding in &report.findings {
            eprintln!("· {}", output::line(finding, 200));
        }
        let mut verified = report.settings;
        if let Some(limit) = args.context_tokens
            && let Some(tokens) = cap(&mut verified, limit)
        {
            eprintln!("· limited to the {tokens} tokens you asked for");
        }
        verified
    };
    if args.agent.is_some() {
        return own_model(context, &args, Some(model)).await;
    }
    let request = Request::Setup {
        root: directory,
        model,
        make_default: args.default,
    };
    let workspace = expect_reply!(context.client.call(request).await, Workspace)?;
    if context.cli.json {
        output::json("workspace", &workspace);
    } else {
        println!(
            "{} uses {}",
            workspace.root.display(),
            workspace.model.describe()
        );
        if !workspace.model.is_local() {
            println!("prompts and file contents the agent reads are sent to that server");
        }
    }
    Ok(())
}

async fn own_model(
    context: &Context,
    args: &Args,
    model: Option<ModelSettings>,
) -> Result<(), ClientError> {
    let name = args.agent.clone().unwrap_or_default();
    let name = AgentName::try_from(name.trim_start_matches('@').to_owned()).map_err(invalid)?;
    let model = model.map(|settings| OwnModel {
        settings,
        takes_outside_work: args.takes_outside_work,
    });
    let workspace = context.workspace().await?;
    let request = Request::AgentModel {
        workspace: workspace.id,
        name,
        model,
    };
    let agent = expect_reply!(context.client.call(request).await, Agent)?;
    if context.cli.json {
        output::json("agent", &agent);
        return Ok(());
    }
    let Some(own) = &agent.model else {
        println!("@{} uses the workspace model again", agent.name);
        return Ok(());
    };
    println!("@{} uses {}", agent.name, own.settings.describe());
    if !own.settings.is_local() {
        println!("what it is asked, its notes and the files it reads are sent to that server");
    }
    if own.takes_outside_work {
        println!("agents on other servers may hand it work, and its reports go back to them");
    } else {
        println!("it takes work only from tasks on the same server, or directly from you");
    }
    Ok(())
}

/// Holds a verified model to a smaller context window the user chose.
fn cap(model: &mut ModelSettings, limit: u32) -> Option<u32> {
    let ModelSettings::OpenaiCompatible {
        context_tokens,
        max_output_tokens,
        ..
    } = model
    else {
        return None;
    };
    if limit >= *context_tokens {
        return None;
    }
    *context_tokens = limit;
    *max_output_tokens = (*max_output_tokens).min(limit / 4).max(1);
    Some(limit)
}

/// The model the flags describe, if they describe one.
async fn requested(context: &Context, args: &Args) -> Result<Option<ModelSettings>, ClientError> {
    if let Some(script) = &args.script {
        return Ok(Some(ModelSettings::Mock {
            script: std::fs::canonicalize(script)?,
        }));
    }
    let Some(model) = &args.model else {
        return Ok(None);
    };
    let (endpoint, server) = match &args.endpoint {
        Some(endpoint) => (endpoint.clone(), kind_of(endpoint)),
        None => locate(context, model).await?,
    };
    let key = args
        .api_key_env
        .clone()
        .map(EnvVarName::try_from)
        .transpose()
        .map_err(invalid)?;
    let mut settings = ModelSettings::openai(
        ModelName::try_from(model.clone()).map_err(invalid)?,
        Endpoint::try_from(endpoint).map_err(invalid)?,
        key,
    );
    if let ModelSettings::OpenaiCompatible {
        tools,
        streaming,
        context_tokens,
        max_output_tokens,
        server: kind,
        keep_alive_secs,
        ..
    } = &mut settings
    {
        *tools = !args.no_tools;
        *streaming = !args.no_stream;
        *context_tokens = args.context_tokens.unwrap_or(*context_tokens);
        *max_output_tokens = args.max_output_tokens.unwrap_or(*max_output_tokens);
        *kind = server;
        *keep_alive_secs = args.keep_alive;
    }
    Ok(Some(settings))
}

/// Recognizes Anthropic's API and the default ports of the supported local servers.
pub(crate) fn kind_of(endpoint: &str) -> ServerKind {
    let url = Endpoint::try_from(endpoint.to_owned()).ok();
    if url.as_ref().and_then(|e| e.url().host_str()) == Some("api.anthropic.com") {
        return ServerKind::Anthropic;
    }
    match url
        .filter(Endpoint::is_loopback)
        .and_then(|e| e.url().port())
    {
        Some(11434) => ServerKind::Ollama,
        Some(1234) => ServerKind::LmStudio,
        _ => ServerKind::Generic,
    }
}

async fn servers(context: &Context) -> Result<Vec<LocalServer>, ClientError> {
    let request = Request::Discover { refresh: false };
    let found = expect_reply!(context.client.call(request).await, Discovered)?;
    Ok(found.servers)
}

/// The one local server that has `model`.
async fn locate(context: &Context, model: &str) -> Result<(String, ServerKind), ClientError> {
    let matches: Vec<LocalServer> = servers(context)
        .await?
        .into_iter()
        .filter(|s| s.models.iter().any(|m| m.name == model && !m.remote))
        .collect();
    match matches.as_slice() {
        [only] => Ok((only.endpoint.clone(), only.server)),
        [] => Err(invalid(format!(
            "no running local server has `{model}`; see `ren settings --discover` or pass --endpoint"
        ))),
        _ => Err(invalid(
            "several local servers have that model; pass --endpoint",
        )),
    }
}

async fn discover(context: &Context) -> Result<(), ClientError> {
    let servers = servers(context).await?;
    if context.cli.json {
        output::json("servers", &servers);
        return Ok(());
    }
    if servers.is_empty() {
        println!("no local model server is running (looked for Ollama and LM Studio)");
    }
    for server in servers {
        println!("{}", server.endpoint);
        if server.models.is_empty() {
            println!("  no models installed");
        }
        for model in server.models {
            let size = model
                .size_bytes
                .map_or_else(String::new, |bytes| format!("{} GB", bytes / 1_000_000_000));
            let mark = if model.recommended {
                "recommended"
            } else {
                model.note.as_deref().unwrap_or("")
            };
            println!("  {:<32} {size:<7} {mark}", output::line(&model.name, 32));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_smaller_window_the_user_chose_survives_verification() -> Result<(), ClientError> {
        let mut model = ModelSettings::openai(
            ModelName::try_from("m".to_owned()).map_err(invalid)?,
            Endpoint::try_from("https://models.example.com/v1".to_owned()).map_err(invalid)?,
            None,
        );
        let verified = model.token_limits().0;
        assert_eq!(cap(&mut model, verified * 2), None);
        assert_eq!(cap(&mut model, 4_000), Some(4_000));
        assert_eq!(model.token_limits(), (4_000, 1_000));
        Ok(())
    }
}
