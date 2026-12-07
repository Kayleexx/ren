//! The terminal workspace: one loop owns the terminal; daemon calls run as tasks.

mod app;
mod attention;
mod layout;
mod overlay;
mod permissions;
mod pet;
mod prefs;
mod setup;
mod setup_view;
mod tasks;
#[cfg(test)]
mod tests;
mod theme;
mod view;

use crate::{
    client::{Client, ClientError, expect_reply},
    commands::Context,
    doctor,
};
use app::{App, Effect, Msg, Snapshot};
use crossterm::{
    event::{DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyEventKind},
    execute,
};
use futures_util::StreamExt;
use protocol::{
    AgentName, Endpoint, EnvVarName, ErrorBody, ErrorKind, EventCursor, HostedProvider, ModelList,
    Permission, PermissionView, Request, RunId, WorkspaceId,
};
use ratatui::DefaultTerminal;
use runtime::{credential, secret::Secret};
use std::{
    io,
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task::AbortHandle,
};

const OFFLINE_RETRY: Duration = Duration::from_secs(3);
const RUN_LIMIT: u32 = 100;
const PRESSURE_CHECK: Duration = Duration::from_secs(10);
const LOW_MEMORY: u64 = 512 << 20;

/// Where the workspace opens.
#[derive(Debug)]
pub(crate) enum Start {
    Work(Option<AgentName>),
    Team,
    Memory,
    NewAgent,
    Setup,
    /// First-time setup on behalf of another command, which then continues.
    SetupOnly,
}

/// Leaves the terminal as it was found, on every exit path.
struct Screen(DefaultTerminal);

impl Screen {
    fn enter() -> io::Result<Self> {
        // `try_init` also restores the terminal if the program panics.
        let terminal = ratatui::try_init()?;
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(Self(terminal))
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        // Restoration is best effort: the terminal may already be gone.
        let _ = execute!(io::stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}

pub(crate) async fn run(context: &Context, start: Start) -> Result<(), ClientError> {
    let (directory, _) = context.directory()?;
    let mut app = App::new(start, directory);
    let ended = session(context, &mut app).await;
    if let Some(workspace) = &app.workspace {
        // Failing to save only repeats the news next time.
        let _ = app.attention.save(context.client.data_dir(), workspace.id);
    }
    ended
}

async fn session(context: &Context, app: &mut App) -> Result<(), ClientError> {
    if std::env::var("TERM").is_ok_and(|term| term == "dumb") {
        return Err(io::Error::other(
            "this terminal cannot show the workspace; use `ren run`, `ren work` or `ren team list`",
        )
        .into());
    }
    let (_, explicit) = context.directory()?;
    let data = context.client.data_dir().to_path_buf();
    let theme_for = |prefs: prefs::Prefs| {
        theme::Theme::detect(prefs.theme, context.cli.no_color, |name| {
            std::env::var(name).ok()
        })
    };
    let reduced = std::env::var_os("REN_REDUCED_MOTION").is_some_and(|v| !v.is_empty());
    app.load_prefs(prefs::Prefs::load(&data), reduced);
    let mut theme = theme_for(app.prefs);
    let mut shown = app.prefs.theme;
    let mut download: Option<AbortHandle> = None;
    let mut sampled: Option<Instant> = None;
    let (messages, mut inbox) = mpsc::channel(256);

    match context.resolve().await {
        Ok(workspace) => {
            app.attention.load(&data, workspace.id);
            app.opened(workspace);
        }
        Err(ClientError::Refused(body)) if body.kind == ErrorKind::NotSetUp => app.onboard(),
        Err(error) => return Err(error),
    }
    let mut screen = Screen::enter()?;
    let mut keys = EventStream::new();
    let mut refresh = tokio::time::interval(OFFLINE_RETRY);
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut effects = app.initial_effects();
    loop {
        for effect in effects.drain(..) {
            match effect {
                Effect::Suspend => {
                    drop(screen);
                    rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)
                        .map_err(io::Error::from)?;
                    screen = Screen::enter()?;
                    screen.0.clear()?;
                }
                // Aborting closes the connection, which cancels the download.
                Effect::CancelPull => {
                    if let Some(task) = download.take() {
                        task.abort();
                    }
                }
                Effect::SavePrefs => {
                    if let Err(error) = app.prefs.save(&data) {
                        app.notice = Some(format!("preferences not saved: {error}"));
                    }
                }
                Effect::Later => {}
                effect => {
                    let pulling = matches!(effect, Effect::Pull(_));
                    let task = perform(effect, app, context, explicit, &messages);
                    if pulling {
                        download = Some(task);
                    }
                }
            }
        }
        if app.quit {
            return Ok(());
        }
        if app.prefs.theme != shown {
            shown = app.prefs.theme;
            theme = theme_for(app.prefs);
        }
        app.pet.now = Instant::now();
        // Memory is checked only when the loop is awake anyway, and rarely.
        if !app.pet.still && sampled.is_none_or(|at| at.elapsed() >= PRESSURE_CHECK) {
            sampled = Some(Instant::now());
            app.pet.strained = runtime::resource::sample()
                .memory_available
                .is_some_and(|free| free < LOW_MEMORY);
        }
        theme.drew.set(false);
        screen.0.draw(|frame| view::draw(app, &theme, frame))?;
        // One deadline: the loop sleeps until something on screen is due to change.
        let nap = app.next_frame(theme.drew.get());
        let message = tokio::select! {
            event = keys.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => Msg::Key(key),
                Some(Ok(Event::Paste(text))) => Msg::Paste(text),
                Some(Ok(_)) => continue,
                // The terminal is gone; work continues in the daemon.
                Some(Err(_)) | None => return Ok(()),
            },
            Some(message) = inbox.recv() => message,
            _ = refresh.tick(), if app.offline => Msg::Tick,
            () = tokio::time::sleep(nap.unwrap_or_default()), if nap.is_some() => continue,
            _ = terminate.recv() => return Ok(()),
            _ = hangup.recv() => return Ok(()),
        };
        app.pet.now = Instant::now();
        effects = app.update(message);
        // Streaming sends many small updates; draw once for all that are already queued.
        while let Ok(message) = inbox.try_recv() {
            effects.extend(app.update(message));
        }
    }
}

fn perform(
    effect: Effect,
    app: &App,
    context: &Context,
    explicit: bool,
    messages: &mpsc::Sender<Msg>,
) -> AbortHandle {
    let client = context.client.clone();
    let messages = messages.clone();
    let workspace = app.workspace.as_ref().map(|w| w.id);
    let directory = app.directory.clone();
    let agent = app.selected.clone();
    let since = app.attention.since();
    let model = app.workspace.as_ref().map_or_else(String::new, |w| {
        format!("model           {}", w.model.describe())
    });
    tokio::spawn(async move {
        let message = match effect {
            Effect::Refresh => match workspace {
                Some(workspace) => Msg::Snapshot(
                    snapshot(&client, workspace, agent, since)
                        .await
                        .map(Box::new),
                ),
                None => return,
            },
            Effect::Watch(after) => Msg::Changed(expect_reply!(
                client.call(Request::Watch { after }).await,
                Changed
            )),
            Effect::Reconnect => Msg::Reconnected(client.ensure_daemon().await),
            Effect::Resolve => {
                let request = Request::Resolve {
                    directory,
                    explicit,
                };
                Msg::Resolved(expect_reply!(client.call(request).await, Workspace))
            }
            Effect::Submit { id, request } => {
                Msg::Submitted(expect_reply!(client.call_as(id, request).await, Accepted))
            }
            Effect::Create { id, request } => {
                Msg::Created(expect_reply!(client.call_as(id, request).await, Agent))
            }
            Effect::Follow(run) => return follow(&client, run, &messages).await,
            Effect::Send(request) => Msg::Sent(client.call(request).await.map(|_| ())),
            Effect::Discover { refresh } => Msg::Discovered(expect_reply!(
                client.call(Request::Discover { refresh }).await,
                Discovered
            )),
            Effect::Connect {
                provider,
                key,
                refresh,
            } => Msg::Listed(connect(&client, provider, key, refresh).await),
            Effect::Pull(model) => Msg::Pulled(pull(&client, model, &messages).await),
            Effect::Probe(model) => Msg::Probed(expect_reply!(
                client.call(Request::Probe { model }).await,
                Probed
            )),
            Effect::Setup(model) => {
                let request = Request::Setup {
                    root: directory,
                    model,
                    make_default: false,
                };
                Msg::Resolved(expect_reply!(client.call(request).await, Workspace))
            }
            Effect::Status => {
                let daemon = match expect_reply!(client.call(Request::Status).await, Status) {
                    Ok(s) => format!(
                        "daemon          running, pid {}, {}",
                        s.pid, s.daemon_version
                    ),
                    Err(error) => format!("daemon          {error}"),
                };
                Msg::Status([vec![daemon, model], doctor::system_lines()].concat())
            }
            Effect::Open(run) => Msg::Opened(expect_reply!(
                client.call(Request::Inspect { run }).await,
                Report
            )),
            Effect::Permissions { agent, change } => {
                let Some(workspace) = workspace else { return };
                let result = rules(&client, workspace, agent.clone(), change).await;
                Msg::Permissions(agent, result)
            }
            Effect::Shutdown => Msg::Stopped(client.shutdown().await.map(|_| ())),
            Effect::Suspend | Effect::CancelPull | Effect::Later | Effect::SavePrefs => return,
        };
        // The receiver is gone only when the UI has closed.
        let _ = messages.send(message).await;
    })
    .abort_handle()
}

/// A typed key goes straight to the keyring; the daemon reads it from there.
async fn connect(
    client: &Client,
    provider: usize,
    key: setup::Hidden,
    refresh: bool,
) -> Result<(HostedProvider, ModelList), ClientError> {
    let preset = &setup::PROVIDERS[provider];
    let invalid = |message: String| {
        ClientError::Refused(ErrorBody {
            kind: ErrorKind::ModelUnavailable,
            message,
        })
    };
    let endpoint = Endpoint::try_from(preset.endpoint.to_owned()).map_err(|e| invalid(e.into()))?;
    let typed = !key.0.trim().is_empty();
    let stored = if typed {
        let secret = Secret::new(key.0.trim().to_owned());
        credential::store(credential::PROGRAM, &endpoint, &secret)
            .await
            .map_err(|e| invalid(e.to_string()))?;
        true
    } else {
        // Without a keyring the environment variable is still a way in.
        matches!(
            credential::lookup(credential::PROGRAM, &endpoint).await,
            Ok(Some(_))
        )
    };
    let variable = (!stored)
        .then(|| EnvVarName::try_from(preset.variable.to_owned()))
        .transpose()
        .map_err(|e| invalid(e.into()))?;
    let access = HostedProvider {
        server: crate::settings::kind_of(preset.endpoint),
        endpoint,
        api_key_env: variable,
        stored_key: stored,
    };
    let request = Request::Models {
        provider: access.clone(),
        refresh,
    };
    let list = expect_reply!(client.call(request).await, Models)?;
    Ok((access, list))
}

async fn pull(
    client: &Client,
    model: String,
    messages: &mpsc::Sender<Msg>,
) -> Result<(), ClientError> {
    let mut connection = client.pull(model).await?;
    while let Some(progress) = connection.next_progress().await? {
        // The receiver is gone only when the UI has closed.
        let _ = messages.send(Msg::Progress(progress)).await;
    }
    Ok(())
}

/// An agent's rules, after changing one if asked.
async fn rules(
    client: &Client,
    workspace: WorkspaceId,
    agent: AgentName,
    change: Option<(String, Permission)>,
) -> Result<Vec<PermissionView>, ClientError> {
    if let Some((tool, permission)) = change {
        let request = Request::SetPermission {
            workspace,
            agent: agent.clone(),
            tool,
            permission,
        };
        client.call(request).await?;
    }
    let request = Request::Permissions { workspace, agent };
    expect_reply!(client.call(request).await, Permissions)
}

async fn snapshot(
    client: &Client,
    workspace: WorkspaceId,
    agent: AgentName,
    since: EventCursor,
) -> Result<Snapshot, ClientError> {
    let agents = expect_reply!(client.call(Request::ListAgents { workspace }).await, Agents)?;
    let request = Request::ListRuns {
        workspace,
        limit: RUN_LIMIT,
    };
    let runs = expect_reply!(client.call(request).await, Runs)?;
    let request = Request::Conversation {
        workspace,
        agent: agent.clone(),
    };
    let conversation = match expect_reply!(client.call(request).await, Conversation) {
        // The selected agent does not exist here; the UI falls back to `main`.
        Err(ClientError::Refused(body)) if body.kind == ErrorKind::UnknownAgent => None,
        other => Some(other?),
    };
    let request = Request::Activity {
        workspace,
        after: since,
    };
    let activity = expect_reply!(client.call(request).await, Activity)?;
    Ok(Snapshot {
        activity: Some(activity),
        agent,
        agents,
        runs,
        conversation,
    })
}

async fn follow(client: &Client, run: RunId, messages: &mpsc::Sender<Msg>) {
    if let Ok(mut connection) = client.follow(run).await {
        while let Ok(update) = connection.next_update().await {
            let done = matches!(update, protocol::Update::Finished { .. });
            if messages.send(Msg::Update(run, update)).await.is_err() || done {
                break;
            }
        }
    }
    let _ = messages.send(Msg::FollowEnded(run)).await;
}
