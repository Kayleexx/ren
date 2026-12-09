//! `ren memory`: the same notes and rules the terminal shows, for scripts and quick edits.

use crate::{
    client::{ClientError, expect_reply},
    commands::{Context, usage},
    output,
};
use clap::{Args, Subcommand};
use protocol::{
    AgentName, MemoryDraft, MemoryEdit, MemoryId, MemoryKind, MemoryView, Request, Urgency,
    WorkspaceId,
};
use std::io::{self, BufRead, Write};

const LISTED: u32 = 200;

#[derive(Debug, Subcommand)]
pub(crate) enum MemoryCommand {
    /// Find notes by their words
    Search {
        #[arg(required = true)]
        query: Vec<String>,
        /// Also search replaced and rejected text
        #[arg(long)]
        history: bool,
    },
    /// Show a note with its sources, history and use
    Inspect { id: String },
    /// Write something down for an agent or the project
    Add(AddArgs),
    /// Replace a note's text; the old text stays in its history
    Correct {
        id: String,
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// Erase a note and what was derived from it
    Forget {
        id: String,
        /// Do not ask
        #[arg(long)]
        yes: bool,
    },
    /// Accept a proposed note or change
    Accept { id: String },
    /// Reject a proposed note or change
    Reject { id: String },
    /// Show or change whether agents learn from conversations
    Learning { switch: Option<Switch> },
}

#[derive(Debug, Args)]
pub(crate) struct AddArgs {
    #[arg(required = true)]
    text: Vec<String>,
    /// fact, method or experience
    #[arg(long, default_value = "fact", value_parser = kind)]
    kind: MemoryKind,
    /// Every task must follow it
    #[arg(long, conflicts_with = "decision")]
    rule: bool,
    /// A project choice that related work should follow
    #[arg(long)]
    decision: bool,
    /// For the whole project; agents need the shared_memory permission to read it
    #[arg(long, conflicts_with = "agent")]
    shared: bool,
    /// Private to this agent [default: main; rules are shared]
    #[arg(long)]
    agent: Option<String>,
    #[arg(long = "topic")]
    topics: Vec<String>,
}

fn kind(text: &str) -> Result<MemoryKind, &'static str> {
    MemoryKind::parse(text).ok_or("expected fact, method or experience")
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum Switch {
    On,
    Off,
}

/// The end of an id is its random part, so a few characters name a note.
fn short(id: MemoryId) -> String {
    let id = id.to_string();
    id[id.len().saturating_sub(8)..].to_owned()
}

fn line(note: &MemoryView) -> String {
    let scope = note
        .owner
        .as_ref()
        .map_or_else(|| "shared".to_owned(), |owner| format!("@{owner}"));
    let mark = match note.status {
        protocol::MemoryStatus::Current => String::new(),
        status => format!("  [{}]", status.as_str()),
    };
    format!(
        "{}  {:<10} {:<9} {:<10} {}{mark}",
        short(note.id),
        note.kind.as_str(),
        note.urgency.as_str(),
        scope,
        output::line(&note.content, 80)
    )
}

async fn list(
    context: &Context,
    workspace: WorkspaceId,
    query: Option<String>,
    history: bool,
) -> Result<Vec<MemoryView>, ClientError> {
    let request = Request::Memories {
        workspace,
        query,
        history,
        limit: LISTED,
    };
    expect_reply!(context.client.call(request).await, Memories)
}

fn show(context: &Context, notes: &[MemoryView]) {
    if context.cli.json {
        output::json("memories", &notes);
    } else if notes.is_empty() {
        println!("nothing remembered");
    } else {
        for note in notes {
            println!("{}", line(note));
        }
    }
}

/// A full id, or the end of one that only one listed note has.
async fn find(
    context: &Context,
    workspace: WorkspaceId,
    text: &str,
) -> Result<MemoryId, ClientError> {
    if let Ok(id) = text.parse() {
        return Ok(id);
    }
    let matching: Vec<MemoryId> = list(context, workspace, None, true)
        .await?
        .into_iter()
        .map(|note| note.id)
        .filter(|id| text.len() >= 4 && id.to_string().ends_with(text))
        .collect();
    match matching[..] {
        [id] => Ok(id),
        _ => Err(usage(format!(
            "`{text}` does not name one note; see `ren memory`"
        ))),
    }
}

async fn detail(
    context: &Context,
    workspace: WorkspaceId,
    memory: MemoryId,
) -> Result<protocol::MemoryDetail, ClientError> {
    let request = Request::Memory { workspace, memory };
    Ok(*expect_reply!(
        context.client.call(request).await,
        MemoryDetail
    )?)
}

pub(crate) async fn run(
    context: &Context,
    command: Option<MemoryCommand>,
) -> Result<(), ClientError> {
    let workspace = context.workspace().await?.id;
    match command {
        None => show(context, &list(context, workspace, None, false).await?),
        Some(MemoryCommand::Search { query, history }) => {
            let found = list(context, workspace, Some(query.join(" ")), history).await?;
            show(context, &found);
        }
        Some(MemoryCommand::Inspect { id }) => {
            let id = find(context, workspace, &id).await?;
            inspect(context, &detail(context, workspace, id).await?);
        }
        Some(MemoryCommand::Add(add)) => {
            let owner = match add.agent {
                Some(name) => Some(AgentName::try_from(name).map_err(usage)?),
                None if add.shared || add.rule => None,
                None => Some(AgentName::main()),
            };
            let urgency = if add.rule {
                Urgency::Rule
            } else if add.decision {
                Urgency::Decision
            } else {
                Urgency::Knowledge
            };
            let draft = MemoryDraft {
                content: add.text.join(" "),
                kind: add.kind,
                urgency,
                owner,
                topics: add.topics,
            };
            let request = Request::Remember { workspace, draft };
            let saved = expect_reply!(context.client.call(request).await, Memories)?;
            show(context, &saved);
        }
        Some(MemoryCommand::Correct { id, text }) => {
            let memory = find(context, workspace, &id).await?;
            let expected = detail(context, workspace, memory).await?.memory.revision;
            let request = Request::Revise {
                workspace,
                memory,
                expected,
                edit: MemoryEdit {
                    content: Some(text.join(" ")),
                    ..MemoryEdit::default()
                },
            };
            let saved = expect_reply!(context.client.call(request).await, Memories)?;
            show(context, &saved);
        }
        Some(MemoryCommand::Forget { id, yes }) => forget(context, workspace, &id, yes).await?,
        Some(MemoryCommand::Accept { id }) => review(context, workspace, &id, true).await?,
        Some(MemoryCommand::Reject { id }) => review(context, workspace, &id, false).await?,
        Some(MemoryCommand::Learning { switch }) => {
            let request = Request::Learning {
                workspace,
                set: switch.map(|s| matches!(s, Switch::On)),
            };
            let view = expect_reply!(context.client.call(request).await, Learning)?;
            if context.cli.json {
                output::json("learning", &view);
                return Ok(());
            }
            let state = if view.enabled { "on" } else { "off" };
            println!("learning {state} · {} waiting", view.pending);
            if let Some(error) = view.last_error {
                println!("last problem: {}", output::line(&error, 200));
            }
        }
    }
    Ok(())
}

fn inspect(context: &Context, detail: &protocol::MemoryDetail) {
    if context.cli.json {
        output::json("memory", detail);
        return;
    }
    let note = &detail.memory;
    println!("{}", line(note));
    println!("id {}", note.id);
    println!("{}", output::clean(&note.content));
    if !note.topics.is_empty() {
        println!("topics: {}", note.topics.join(", "));
    }
    if let Some(target) = note.replaces {
        println!("would replace: {}", short(target));
    }
    println!("sources:");
    for source in &detail.evidence {
        let said = source.quote.as_deref().unwrap_or(&source.source);
        println!("  {}", output::line(said, 100));
    }
    println!("history:");
    for revision in &detail.revisions {
        println!(
            "  {} · {} · {}",
            revision.revision,
            revision.author.as_str(),
            output::line(&revision.content, 80)
        );
    }
    if !detail.used_by.is_empty() {
        println!("given to:");
        for used in &detail.used_by {
            let again = if used.refreshed > 0 {
                " · refreshed when this changed"
            } else {
                ""
            };
            println!(
                "  @{} · {}{again}",
                used.agent,
                output::line(&used.input, 80)
            );
        }
    }
}

async fn forget(
    context: &Context,
    workspace: WorkspaceId,
    id: &str,
    yes: bool,
) -> Result<(), ClientError> {
    let memory = find(context, workspace, id).await?;
    let found = detail(context, workspace, memory).await?;
    if !yes {
        if !context.interactive() {
            return Err(usage("forgetting needs --yes outside a terminal"));
        }
        eprint!(
            "Forget \"{}\"? Its text is erased and tasks that saw it are no longer replayed to \
             models. Your own task history and backups keep what they hold. [y/N] ",
            output::line(&found.memory.content, 80)
        );
        io::stderr().flush()?;
        let mut answer = String::new();
        io::stdin().lock().read_line(&mut answer)?;
        if !answer.trim().eq_ignore_ascii_case("y") {
            return Err(usage("nothing was forgotten"));
        }
    }
    let request = Request::Forget {
        workspace,
        memory,
        expected: found.memory.revision,
    };
    let derived = expect_reply!(context.client.call(request).await, Forgotten)?;
    if context.cli.json {
        output::json("derived_forgotten", &derived);
    } else {
        println!("forgotten, with {derived} derived note(s)");
    }
    Ok(())
}

async fn review(
    context: &Context,
    workspace: WorkspaceId,
    id: &str,
    accept: bool,
) -> Result<(), ClientError> {
    let memory = find(context, workspace, id).await?;
    let request = Request::Review {
        workspace,
        memory,
        accept,
    };
    context.client.call(request).await?;
    if context.cli.json {
        output::json("reviewed", &accept);
    } else {
        println!("{}", if accept { "accepted" } else { "rejected" });
    }
    Ok(())
}
