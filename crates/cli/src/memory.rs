//! `ren memory`: the same notes and rules the terminal shows, for scripts and quick edits.

use crate::tui::words;
use crate::{
    client::{ClientError, expect_reply},
    commands::{Context, usage},
    output, when,
};
use clap::{Args, Subcommand};
use protocol::{
    AgentName, ConnectionQuery, LearningMode, MemoryDraft, MemoryEdit, MemoryId, MemoryKind,
    MemoryView, Request, Timestamp, Urgency, WorkspaceId,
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
    #[command(about = "Explore recorded relationships as an agent")]
    Connections {
        #[arg(help = "Entity key or display name")]
        entity: String,
        #[arg(long, default_value = "main")]
        agent: String,
        #[arg(long, help = "When it was true: yesterday, 3 days ago or 2026-12-24")]
        valid_at: Option<String>,
        #[arg(long, help = "Limit to claims recorded by this sequence")]
        recorded_through: Option<i64>,
        #[arg(long, help = "Continue with claims older than this entry")]
        before: Option<i64>,
        #[arg(long, help = "Include claims from every period, not only now")]
        all_periods: bool,
    },
    #[command(
        hide = true,
        about = "Rebuild the local connection index in the background"
    )]
    RebuildConnections,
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
    #[command(about = "Look back over finished tasks and suggest what to remember")]
    Dream {
        #[arg(long, help = "Go through all older tasks too, in batches")]
        deep: bool,
        #[arg(long, help = "Stop a dream that was asked for")]
        stop: bool,
    },
    /// Show or change whether agents learn from conversations
    Learning {
        switch: Option<Switch>,
        #[arg(long, help = "Tokens a hosted model may use for learning each day")]
        limit: Option<u64>,
    },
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
    Auto,
    On,
    Manual,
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
    let stale = if note.stale { "  [source changed]" } else { "" };
    format!(
        "{}  {:<10} {:<9} {:<10} {}{mark}{stale}",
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
        Some(MemoryCommand::Connections {
            entity,
            agent,
            valid_at,
            recorded_through,
            before,
            all_periods,
        }) => {
            let agent = AgentName::try_from(agent).map_err(usage)?;
            let names_for = agent.clone();
            let zone = when::zone();
            let valid_at = match valid_at {
                None => None,
                Some(typed) => match typed.parse() {
                    Ok(ms) => Some(ms),
                    Err(_) => when::parse(&typed, when::today(&zone), &zone).map_err(usage)?,
                },
            };
            let query = ConnectionQuery {
                alias: Some(entity.clone()),
                valid_at: valid_at.map(Timestamp),
                recorded_through,
                before,
                periods: all_periods,
                ..ConnectionQuery::default()
            };
            let request = Request::Connections {
                workspace,
                agent: agent.clone(),
                query: query.clone(),
            };
            let mut view = expect_reply!(context.client.call(request).await, Connections)?;
            if view.claims.is_empty()
                && entity.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || matches!(byte, b'-' | b'_')
                })
            {
                let request = Request::Connections {
                    workspace,
                    agent,
                    query: ConnectionQuery {
                        alias: None,
                        entity: Some(entity.clone()),
                        ..query
                    },
                };
                view = expect_reply!(context.client.call(request).await, Connections)?;
            }
            if context.cli.json {
                output::json("connections", &view);
            } else {
                if let Some(valid_at) = valid_at {
                    println!("As of {}", when::show(valid_at, &zone));
                }
                if let Some(recorded_through) = recorded_through {
                    println!("What Ren knew · through recorded entry {recorded_through}");
                }
                for claim in &view.claims {
                    let conflict = if claim.conflicting {
                        " · competing claim"
                    } else {
                        ""
                    };
                    println!(
                        "{} — {} → {}  [{}@{}, recorded {}{}]",
                        claim.subject_label,
                        claim.predicate.replace('_', " "),
                        claim.object_label,
                        claim.memory,
                        claim.revision,
                        claim.recorded_sequence,
                        conflict
                    );
                    if let Some(evidence) = &claim.evidence {
                        println!(
                            "  {} · sha256 {} · observed {}",
                            evidence.locator, evidence.sha256, evidence.observed_at.0
                        );
                    }
                }
                if view.claims.is_empty() {
                    let request = Request::Entities {
                        workspace,
                        agent: names_for,
                        text: entity,
                    };
                    let found = expect_reply!(context.client.call(request).await, Entities)?;
                    for close in &found.matches {
                        println!("did you mean {}?", close.name);
                    }
                }
                if view.lagging {
                    println!("connections are updating · use ren memory search for notes");
                } else if view.claims.is_empty() && !view.limited {
                    println!("no matching connections");
                }
                if view.limited {
                    if view.claims.is_empty() {
                        println!(
                            "graph query limit reached · narrow the query or use ren memory search"
                        );
                    } else {
                        match view.next {
                            Some(next) => println!("older links exist · add --before {next}"),
                            None => println!("showing a bounded neighborhood"),
                        }
                    }
                }
            }
        }
        Some(MemoryCommand::RebuildConnections) => {
            context.client.call(Request::RebuildConnections).await?;
            println!("connections rebuild queued");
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
        Some(MemoryCommand::Dream { deep, stop }) => {
            let request = Request::Dream {
                workspace,
                deep,
                stop,
            };
            let view = expect_reply!(context.client.call(request).await, Learning)?;
            if context.cli.json {
                output::json("learning", &view);
                return Ok(());
            }
            println!(
                "{}",
                match (stop, view.mode) {
                    (true, _) => "dreaming stopped",
                    (false, LearningMode::Off) =>
                        "learning is off; `memory learning auto` turns it on",
                    (false, LearningMode::Auto) if view.hosted =>
                        "your model is hosted; `memory learning on` allows the cost",
                    (false, _) if view.review_first =>
                        "too many suggestions are waiting; accept or reject some in Memory first",
                    (false, _) =>
                        "dreaming when nothing else is running; suggestions appear in Memory",
                }
            );
        }
        Some(MemoryCommand::Learning { switch, limit }) => {
            let request = Request::Learning {
                workspace,
                set: switch.map(|switch| match switch {
                    Switch::Auto => LearningMode::Auto,
                    Switch::On => LearningMode::On,
                    Switch::Manual => LearningMode::Manual,
                    Switch::Off => LearningMode::Off,
                }),
                limit,
            };
            let view = expect_reply!(context.client.call(request).await, Learning)?;
            if context.cli.json {
                output::json("learning", &view);
                return Ok(());
            }
            println!("learning {} · {} waiting", view.mode.as_str(), view.pending);
            if view.hosted && view.mode == LearningMode::Auto {
                println!(
                    "your model is hosted, so nothing is spent; `memory learning on` allows it"
                );
            } else if view.hosted && view.mode != LearningMode::Off {
                println!(
                    "{} of {} used today",
                    words(view.used_today),
                    words(view.daily_limit)
                );
            }
            if view.connection_proposals > 0 {
                println!(
                    "{} suggested connections to review in Memory",
                    view.connection_proposals
                );
            }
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
             models. The task it came from keeps its own text until you delete that task. [y/N] ",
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
    let erased = expect_reply!(context.client.call(request).await, Forgotten)?;
    if context.cli.json {
        output::json("derived_forgotten", &erased.notes);
    } else {
        println!("forgotten, with {} derived note(s)", erased.notes);
    }
    if let Some(why) = &erased.left {
        eprintln!("{}", crate::client::left(why));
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
