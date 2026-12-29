//! The terminal workspace: one loop owns the terminal; daemon calls run as tasks.

mod app;
mod attention;
mod avatar;
mod changes;
mod chats;
mod clipboard;
mod composer;
mod creatures;
mod example;
mod execution;
mod finder;
mod highlight;
mod inline;
mod inspector;
mod intent;
mod journal;
mod kit;
pub(crate) use kit::{many, tokens, tokens_of};
mod layout;
mod lounge;
mod markdown;
mod memory;
mod memory_map;
mod memory_view;
mod motion;
mod objective;
mod overlay;
mod permissions;
mod pet;
mod picker;
mod pixel;
mod prefs;
mod receipt;
mod review;
mod runs;
mod setup;
mod setup_presets;
mod setup_view;
mod sidebar;
mod small;
mod steps;
mod suggest;
mod sure;
mod tasks;
mod team;
#[cfg(test)]
mod tests;
mod theme;
mod usage;
mod view;
mod welcome;

use crate::{
    client::{Client, ClientError, expect_reply},
    commands::Context,
    doctor,
};
use app::{App, Effect, Msg, Snapshot};
use crossterm::{
    event::{
        DisableBracketedPaste, EnableBracketedPaste, Event, EventStream, KeyCode, KeyEvent,
        KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
    },
    execute,
};
use futures_util::StreamExt;
pub(crate) use memory::ago;
pub(crate) use objective::grouped;
use protocol::{
    AgentName, Endpoint, EnvVarName, ErrorBody, ErrorKind, EventCursor, HostedProvider, KeptView,
    ModelList, Permission, PermissionView, Request, Response, RunId, SessionChange, SessionId,
    SessionView, WorkspaceId,
};
use ratatui::DefaultTerminal;
use ratatui::backend::Backend as _;
use runtime::{credential, model::KEY_REJECTED, secret::Secret};
use std::{
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::mpsc,
    task::AbortHandle,
};

const OFFLINE_RETRY: Duration = Duration::from_secs(3);
const RUN_LIMIT: u32 = 100;
const BATCH: usize = 64;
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
        let _ = mouse(false);
        if self.0.show_cursor().is_err()
            && let Ok(nowhere) = std::fs::File::options().write(true).open("/dev/null")
        {
            let _ = rustix::stdio::dup2_stderr(&nowhere);
        }
        let _ = ratatui::try_restore();
    }
}

// Button presses only: motion reporting would wake the loop on every mouse move.
fn mouse(capture: bool) -> io::Result<()> {
    let sequence: &[u8] = if capture {
        b"\x1b[?1000h\x1b[?1006h"
    } else {
        b"\x1b[?1006l\x1b[?1000l"
    };
    let mut out = io::stdout();
    out.write_all(sequence)?;
    out.flush()
}

pub(crate) async fn run(context: &Context, start: Start) -> Result<(), ClientError> {
    let directory = context.directory()?;
    let home = !matches!(start, Start::Work(Some(_)));
    let mut app = App::new(start, directory);
    app.home = home;
    app.notice.clone_from(&context.warning);
    let ended = session(context, &mut app).await;
    if let Some(workspace) = &app.workspace {
        // Failing to save only repeats the news next time.
        let _ = app.attention.save(context.client.data_dir(), workspace.id);
        let _ = app.place().save(context.client.data_dir(), workspace.id);
    }
    ended
}

async fn session(context: &Context, app: &mut App) -> Result<(), ClientError> {
    if std::env::var("TERM").is_ok_and(|term| term == "dumb") {
        return Err(io::Error::other(
            "this terminal cannot show the workspace; use `ren run`, `ren work` or `ren team`",
        )
        .into());
    }
    let data = context.client.data_dir().to_path_buf();
    let theme_for = |prefs: &prefs::Prefs| {
        theme::Theme::detect(prefs.theme, context.cli.no_color, |name| {
            std::env::var(name).ok()
        })
    };
    let reduced = std::env::var_os("REN_REDUCED_MOTION").is_some_and(|v| !v.is_empty());
    app.load_prefs(prefs::Prefs::load(&data), reduced);
    let mut theme = theme_for(&app.prefs);
    let mut shown = app.prefs.theme;
    let mut download: Option<AbortHandle> = None;
    let mut bypass: Option<AbortHandle> = None;
    let mut sampled: Option<Instant> = None;
    let (messages, mut inbox) = mpsc::channel(256);

    match context.resolve().await {
        Ok(workspace) => {
            app.attention.load(&data, workspace.id);
            app.restore(prefs::Place::load(&data, workspace.id));
            app.opened(workspace);
        }
        Err(ClientError::Refused(body)) if body.kind == ErrorKind::NotSetUp => {
            let known = context.client.call(Request::DefaultWorkspace).await;
            if let Ok(known) = expect_reply!(known, Workspace) {
                app.new_folder(*known);
            } else if app.prefs.explore {
                app.exploring = true;
            } else {
                app.onboard();
            }
        }
        Err(error) => return Err(error),
    }
    let mut screen = Screen::enter()?;
    let mut keys = EventStream::new();
    let mut refresh = tokio::time::interval(OFFLINE_RETRY);
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut effects = app.initial_effects();
    let mut clickable = false;
    let mut pressed: Option<Press> = None;
    let mut redraw = true;
    let mut drawn = Instant::now();
    loop {
        effects.extend(app.sample_usage());
        let mut effects_later = Vec::new();
        for effect in effects.drain(..) {
            match effect {
                Effect::Edit(text) => {
                    drop(screen);
                    let edited = edit(&data, &text).await;
                    screen = Screen::enter()?;
                    screen.0.clear()?;
                    clickable = false;
                    if let Some(images) = &theme.images {
                        images.borrow_mut().forget();
                    }
                    effects_later.push(app.update(Msg::Edited(edited)));
                }
                Effect::Suspend => {
                    drop(screen);
                    rustix::process::kill_current_process_group(rustix::process::Signal::TSTP)
                        .map_err(io::Error::from)?;
                    screen = Screen::enter()?;
                    screen.0.clear()?;
                    clickable = false;
                    if let Some(images) = &theme.images {
                        images.borrow_mut().forget();
                    }
                }
                // Aborting closes the connection, which cancels the download.
                Effect::CancelPull => {
                    if let Some(task) = download.take() {
                        task.abort();
                    }
                }
                Effect::EndBypass => {
                    if let Some(task) = bypass.take() {
                        task.abort();
                    }
                }
                Effect::SavePrefs => {
                    if let Err(error) = app.prefs.save(&data) {
                        app.notice = Some(format!("preferences not saved: {error}"));
                    }
                }
                Effect::Later => {}
                Effect::Memory(ask) if app.quit => {
                    if let Some(change) = ask.change {
                        context.client.call(*change).await?;
                    }
                }
                Effect::Copy(text) => {
                    app.notice = Some(clipboard::copy(&text, &mut io::stdout()).await);
                }
                effect => {
                    let pulling = matches!(effect, Effect::Pull(_) | Effect::SignIn);
                    let bypassing = matches!(effect, Effect::Bypass(..));
                    let task = perform(effect, app, context, &messages);
                    if pulling {
                        download = Some(task);
                    } else if bypassing {
                        bypass = Some(task);
                    }
                }
            }
        }
        effects.extend(effects_later.into_iter().flatten());
        if app.quit {
            return Ok(());
        }
        if app.prefs.theme != shown {
            shown = app.prefs.theme;
            theme = theme_for(&app.prefs);
        }
        app.pet.now = Instant::now();
        // Memory is checked only when the loop is awake anyway, and rarely.
        if !app.pet.still && sampled.is_none_or(|at| at.elapsed() >= PRESSURE_CHECK) {
            sampled = Some(Instant::now());
            app.pet.strained = runtime::resource::sample()
                .memory_available
                .is_some_and(|free| free < LOW_MEMORY);
        }
        if redraw {
            theme.next_frame();
            if let Some(images) = &theme.images {
                images
                    .borrow_mut()
                    .measure(screen.0.backend_mut().window_size().ok());
            }
            screen.0.draw(|frame| view::draw(app, &theme, frame))?;
            if let Some(images) = &theme.images {
                let mut out = io::stdout();
                out.write_all(images.borrow_mut().take().as_bytes())?;
                out.flush()?;
            }
            drawn = Instant::now();
        }
        redraw = true;
        // Capturing the mouse takes over text selection, so never while text worth copying shows.
        let wanted = app.prefs.mouse && !theme.targets.borrow().is_empty();
        if wanted != clickable {
            mouse(wanted)?;
            clickable = wanted;
        }
        // One deadline: the loop sleeps until something on screen is due to change.
        let avatars = theme
            .due
            .get()
            .map(|due| Duration::from_millis(due).saturating_sub(drawn.elapsed()));
        let nap = app.next_frame(theme.drew.get(), avatars);
        let message = tokio::select! {
            biased;
            event = keys.next() => match event {
                Some(Ok(Event::Key(key))) if key.kind != KeyEventKind::Release => Msg::Key(key),
                Some(Ok(Event::Paste(text))) => Msg::Paste(text),
                Some(Ok(Event::Mouse(event))) => {
                    match clicked(event, &mut pressed, &theme) {
                        Some(message) => message,
                        None => continue,
                    }
                }
                Some(Ok(Event::Resize(..))) => {
                    pressed = None;
                    continue;
                }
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
        let mut quiet = app.quiet;
        for _ in 0..BATCH {
            let Ok(message) = inbox.try_recv() else { break };
            effects.extend(app.update(message));
            quiet &= app.quiet;
        }
        redraw = !quiet;
    }
}

type Press = ((u16, u16), Option<app::Click>);

fn clicked(event: MouseEvent, pressed: &mut Option<Press>, theme: &theme::Theme) -> Option<Msg> {
    let arrow = |code| Msg::Key(KeyEvent::new(code, KeyModifiers::NONE));
    let at = (event.column, event.row);
    match event.kind {
        MouseEventKind::Down(MouseButton::Left) => {
            *pressed = Some((at, theme.click_at(at.0, at.1)));
            None
        }
        MouseEventKind::Up(MouseButton::Left)
            if pressed.take().is_some_and(|(from, target)| {
                from == at && target == theme.click_at(at.0, at.1)
            }) =>
        {
            let seat = theme.seat.get();
            match theme.click_at(at.0, at.1) {
                Some(click) => Some(Msg::Click(click)),
                None => seat
                    .is_some_and(|seat| seat.contains(at.into()))
                    .then_some(Msg::Greet),
            }
        }
        MouseEventKind::ScrollUp => Some(arrow(KeyCode::Up)),
        MouseEventKind::ScrollDown => Some(arrow(KeyCode::Down)),
        _ => None,
    }
}

fn perform(
    effect: Effect,
    app: &App,
    context: &Context,
    messages: &mpsc::Sender<Msg>,
) -> AbortHandle {
    let client = context.client.clone();
    let messages = messages.clone();
    let workspace = app.workspace.as_ref().map(|w| w.id);
    let root = app.workspace.as_ref().map(|w| w.root.clone());
    let directory = app.directory.clone();
    let agent = app.selected.clone();
    let since = app.attention.since();
    let model = app.workspace.as_ref().map_or_else(String::new, |w| {
        format!("model           {}", w.model.describe())
    });
    tokio::spawn(async move {
        let message = match effect {
            Effect::Refresh => match workspace.zip(root) {
                Some((workspace, root)) => Msg::Snapshot(
                    snapshot(&client, root, workspace, agent, since)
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
                let request = Request::Resolve { directory };
                Msg::Resolved(
                    expect_reply!(client.call(request).await, Workspace).map(|view| *view),
                )
            }
            Effect::Submit { id, request } => {
                Msg::Submitted(expect_reply!(client.call_as(id, request).await, Accepted))
            }
            Effect::Create { id, request } => Msg::Created(
                expect_reply!(client.call_as(id, request).await, Agent).map(|agent| *agent),
            ),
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
                variable,
            } => Msg::Listed(connect(&client, provider, key, refresh, variable).await),
            Effect::SignIn => Msg::Listed(sign_in(&client, &messages).await),
            Effect::SignOut => Msg::SignedOut(match client.call(Request::SignOut).await {
                Ok(Response::SignedOut { confirmed }) => Ok(confirmed),
                Ok(_) => Err(ClientError::Unexpected),
                Err(error) => Err(error),
            }),
            Effect::Pull(model) => Msg::Pulled(pull(&client, model, &messages).await),
            Effect::Prices(provider, name) => {
                Msg::Priced(prices(&client, provider, &name).await.is_ok())
            }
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
                Msg::Resolved(
                    expect_reply!(client.call(request).await, Workspace).map(|view| *view),
                )
            }
            Effect::Status => {
                let size = |process| {
                    usage::read(process).map_or_else(
                        |_| "unknown".to_owned(),
                        |reading| format!("{} MB", reading.rss_kb / 1024),
                    )
                };
                let (daemon, served) =
                    match expect_reply!(client.call(Request::Status).await, Status) {
                        Ok(s) => (
                            format!(
                                "in background   running, process {}, {} ({})",
                                s.pid, s.daemon_version, s.revision
                            ),
                            size(Some(s.pid)),
                        ),
                        Err(error) => (format!("in background   {error}"), "unknown".to_owned()),
                    };
                let used = format!(
                    "memory use      this window {}, in background {served}",
                    size(None)
                );
                Msg::Status([vec![daemon, model, used], doctor::system_lines()].concat())
            }
            Effect::Search { query, scope } => {
                let Some(workspace) = workspace else { return };
                let request = Request::Search {
                    workspace,
                    query: query.clone(),
                    scope,
                };
                Msg::Found(
                    query,
                    scope,
                    expect_reply!(client.call(request).await, Found),
                )
            }
            Effect::Chats {
                query,
                archived,
                change,
            } => {
                let Some(workspace) = workspace else { return };
                let list = conversations(&client, workspace, query.clone(), archived, change).await;
                Msg::Chats(query, archived, list)
            }
            Effect::Preview(text) => {
                let Some(workspace) = workspace else { return };
                let request = Request::Attachments {
                    workspace,
                    agent,
                    text: text.clone(),
                };
                let reply = expect_reply!(client.call(request).await, Attachments);
                Msg::Previewed(text, reply)
            }
            Effect::Inspect(run) => Msg::Inspected(inspect(&client, run).await),
            Effect::Keep(workspace, run) => Msg::Kept(keep(&client, workspace, run).await),
            Effect::Again(workspace, run) => Msg::Again(run, check(&client, workspace, run).await),
            Effect::Diff(operation) => Msg::Diff(
                operation,
                expect_reply!(client.call(Request::Diff { operation }).await, Diff),
            ),
            Effect::UndoPreview(run) => Msg::UndoSeen(
                run,
                expect_reply!(client.call(Request::UndoPreview { run }).await, Undone),
            ),
            Effect::Undo(run) => Msg::Undone(expect_reply!(
                client.call(Request::Undo { run }).await,
                Undone
            )),
            Effect::Draft(run) => Msg::Drafted(
                run,
                expect_reply!(client.call(Request::Draft { run }).await, Draft).map(|view| *view),
            ),
            Effect::Apply(run, keep_mine, partial) => Msg::Applied(
                run,
                expect_reply!(
                    client
                        .call(Request::Apply {
                            run,
                            keep_mine,
                            partial
                        })
                        .await,
                    Undone
                ),
            ),
            Effect::Discard(run, again) => Msg::Discarded(
                again,
                expect_reply!(client.call(Request::Discard { run }).await, Draft).map(|view| *view),
            ),
            Effect::Bypass(id, agent) => {
                let Some(workspace) = workspace else { return };
                let ended = client.bypass(workspace, agent).await;
                Msg::BypassEnded(id, ended)
            }
            Effect::Delete(run) => Msg::Deleted(
                run,
                expect_reply!(client.call(Request::DeleteTask { run }).await, Forgotten),
            ),
            Effect::Context(run, call) => Msg::Context(expect_reply!(
                client.call(Request::Context { run, call }).await,
                Context
            )),
            Effect::Open(run) => Msg::Opened(expect_reply!(
                client.call(Request::Inspect { run }).await,
                Report
            )),
            Effect::Permissions { agent, change } => {
                let Some(workspace) = workspace else { return };
                let result = rules(&client, workspace, agent.clone(), change).await;
                Msg::Permissions(agent, result)
            }
            Effect::Memory(ask) => {
                let Some(workspace) = workspace else { return };
                Msg::Memory(memory::load(&client, workspace, *ask).await)
            }
            Effect::Names(agent, text) => {
                let Some(workspace) = workspace else { return };
                let request = Request::Entities {
                    workspace,
                    agent,
                    text: text.clone(),
                };
                Msg::Names(text, expect_reply!(client.call(request).await, Entities))
            }
            Effect::Usage(known) => return sample(&client, known, messages).await,
            Effect::Shutdown => Msg::Stopped(client.shutdown().await.map(|_| ())),
            Effect::Suspend
            | Effect::CancelPull
            | Effect::EndBypass
            | Effect::Later
            | Effect::SavePrefs
            | Effect::Copy(_)
            | Effect::Edit(_) => return,
        };
        // The receiver is gone only when the UI has closed.
        let _ = messages.send(message).await;
    })
    .abort_handle()
}

async fn prices(
    client: &Client,
    provider: protocol::HostedProvider,
    name: &str,
) -> Result<(), ClientError> {
    for refresh in [false, true] {
        let provider = provider.clone();
        let request = Request::Models { provider, refresh };
        let known: protocol::ModelList = expect_reply!(client.call(request).await, Models)?;
        if known.models.iter().any(|model| model.id == name) {
            break;
        }
    }
    Ok(())
}

async fn sample(client: &Client, known: Option<u32>, messages: mpsc::Sender<Msg>) {
    let pid = match known {
        Some(pid) => Ok(pid),
        None => expect_reply!(client.call(Request::Status).await, Status).map(|s| s.pid),
    };
    let pid = match pid {
        Ok(pid) => pid,
        Err(error) => {
            let _ = messages.send(Msg::Usage(Err(error))).await;
            return;
        }
    };
    tokio::task::spawn_blocking(move || {
        let read = usage::read(None).map(|tui| usage::Sampled {
            pid,
            tui,
            daemon: usage::read(Some(pid)).ok(),
        });
        let _ = messages.blocking_send(Msg::Usage(read.map_err(ClientError::from)));
    });
}

async fn conversations(
    client: &Client,
    workspace: WorkspaceId,
    query: String,
    archived: bool,
    change: Option<(SessionId, SessionChange)>,
) -> Result<Vec<SessionView>, ClientError> {
    if let Some((session, change)) = change {
        let request = Request::ChangeSession {
            workspace,
            session,
            change,
        };
        client.call(request).await?;
    }
    let request = Request::Sessions {
        workspace,
        query: Some(query),
        archived,
    };
    expect_reply!(client.call(request).await, Sessions)
}

async fn keep(
    client: &Client,
    workspace: WorkspaceId,
    run: RunId,
) -> Result<Vec<KeptView>, ClientError> {
    expect_reply!(client.call(Request::Keep { run, on: true }).await, Run)?;
    check(client, workspace, run).await
}

async fn check(
    client: &Client,
    workspace: WorkspaceId,
    run: RunId,
) -> Result<Vec<KeptView>, ClientError> {
    let request = Request::Check {
        workspace,
        run: Some(run),
    };
    expect_reply!(client.call(request).await, Kept)
}

async fn inspect(client: &Client, run: RunId) -> Result<Box<inspector::Inspected>, ClientError> {
    let report = expect_reply!(client.call(Request::Inspect { run }).await, Report)?;
    let request = Request::Context { run, call: None };
    let context = match expect_reply!(client.call(request).await, Context) {
        Err(ClientError::Refused(_)) => None,
        other => Some(other?),
    };
    Ok(Box::new(inspector::Inspected { report, context }))
}

async fn edit(data: &Path, text: &str) -> Result<String, String> {
    let editor = std::env::var("VISUAL")
        .or_else(|_| std::env::var("EDITOR"))
        .map_err(|_| {
            "tell your shell which editor you use first, such as: export EDITOR=nano".to_owned()
        })?;
    let mut words = editor.split_whitespace();
    let program = words
        .next()
        .ok_or("EDITOR is empty in your shell; set it to your editor's name")?;
    let path = data.join("compose.md");
    let failed = |error: io::Error| format!("editor: {error}");
    std::fs::write(&path, text).map_err(failed)?;
    let status = tokio::process::Command::new(program)
        .args(words)
        .arg(&path)
        .status()
        .await;
    let edited = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    match status {
        Ok(status) if status.success() => edited.map_err(failed),
        Ok(status) => Err(format!(
            "editor ended with {status}; your draft is unchanged"
        )),
        Err(error) => Err(failed(error)),
    }
}

/// A typed key goes straight to the keyring; the daemon reads it from there.
async fn connect(
    client: &Client,
    provider: usize,
    key: setup::Hidden,
    refresh: bool,
    named: Option<String>,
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
    let app = preset.app();
    let mut earlier = None;
    let stored = if app.is_some() {
        false
    } else if typed {
        let secret = Secret::new(key.0.trim().to_owned());
        let found = credential::lookup(credential::PROGRAM, &endpoint).await;
        earlier = found.ok().flatten();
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
    let stored = stored && named.is_none();
    let asked = named.unwrap_or_else(|| preset.variable.to_owned());
    let variable = (!stored && app.is_none())
        .then(|| EnvVarName::try_from(asked.clone()))
        .transpose()
        .map_err(|e| invalid(e.into()))?;
    let access = HostedProvider {
        server: app.unwrap_or_else(|| crate::settings::kind_of(preset.endpoint)),
        endpoint,
        api_key_env: variable,
        stored_key: stored,
    };
    let request = Request::Models {
        provider: access.clone(),
        refresh,
    };
    let listed = client.call(request).await;
    if let Err(ClientError::Refused(refused)) = &listed
        && typed
        && refused.message.contains(KEY_REJECTED)
    {
        credential::put_back(credential::PROGRAM, &access.endpoint, earlier)
            .await
            .map_err(|e| invalid(e.to_string()))?;
    }
    let unseen = format!("environment variable {asked} is not set");
    if let Err(ClientError::Refused(refused)) = &listed
        && refused.message.contains(&unseen)
        && std::env::var_os(&asked).is_some()
    {
        return Err(invalid(format!(
            "Ren's background program started before {asked} was set. Run /shutdown, open ren \
             again, then connect."
        )));
    }
    Ok((access, expect_reply!(listed, Models)?))
}

async fn sign_in(
    client: &Client,
    messages: &mpsc::Sender<Msg>,
) -> Result<(HostedProvider, ModelList), ClientError> {
    let mut plan = expect_reply!(client.call(Request::Plan).await, Plan)?;
    if !plan.signed_in {
        let mut connection = client.sign_in().await?;
        plan = loop {
            match connection.next_sign_in().await? {
                Ok(plan) => break plan,
                Err(address) => {
                    open(&address);
                    let _ = messages.send(Msg::SigningIn(address)).await;
                }
            }
        };
    }
    let request = Request::Models {
        provider: plan.access.clone(),
        refresh: true,
    };
    let list = expect_reply!(client.call(request).await, Models)?;
    Ok((plan.access, list))
}

fn open(address: &str) {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let opened = tokio::process::Command::new(program)
        .arg(address)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    if let Ok(mut browser) = opened {
        tokio::spawn(async move { browser.wait().await });
    }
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
    root: PathBuf,
    workspace: WorkspaceId,
    agent: AgentName,
    since: EventCursor,
) -> Result<Snapshot, ClientError> {
    let runs_request = Request::ListRuns {
        workspace,
        limit: RUN_LIMIT,
    };
    let conversation_request = Request::Conversation {
        workspace,
        agent: agent.clone(),
    };
    let activity_request = Request::Activity {
        workspace,
        after: since,
    };
    let place = Request::Resolve { directory: root };
    let (place, agents, runs, conversation, activity) = tokio::join!(
        client.call(place),
        client.call(Request::ListAgents { workspace }),
        client.call(runs_request),
        client.call(conversation_request),
        client.call(activity_request),
    );
    let agents = expect_reply!(agents, Agents)?;
    let runs = expect_reply!(runs, Runs)?;
    let conversation = match expect_reply!(conversation, Conversation) {
        Err(ClientError::Refused(body)) if body.kind == ErrorKind::UnknownAgent => None,
        other => Some(other?),
    };
    let activity = expect_reply!(activity, Activity)?;
    let place = expect_reply!(place, Workspace)?;
    Ok(Snapshot {
        workspace: (place.id == workspace).then_some(*place),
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
