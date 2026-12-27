use super::{ModelError, claude_code, local::HOSTED_CONTEXT};
use protocol::{AppSignIn, ModelList, ModelReport, ModelSettings, ServerKind, SignIn};
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions, kill_process_group, waitid};
use serde_json::Value;
use std::{
    fs::{self, DirBuilder, OpenOptions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
    runtime::Handle,
    time,
};

const FOLDERS: &str = "apps";
const MAX_LINE: usize = 8 * 1024 * 1024;
const MAX_OUTPUT: usize = 64 * 1024 * 1024;
const MAX_REPLY: usize = 8 * 1024 * 1024;
pub(super) const SHORT: Duration = Duration::from_secs(30);
const ENDING: Duration = Duration::from_millis(50);
const ENDING_CHECKS: u32 = 40;

pub(crate) fn clear(data_dir: &Path) {
    if let Err(error) = fs::remove_dir_all(data_dir.join(FOLDERS))
        && error.kind() != io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove leftover app folders");
    }
}

pub(super) struct Folder(PathBuf);

impl Folder {
    pub(super) fn new(data_dir: &Path) -> Result<Self, ModelError> {
        let path = data_dir
            .join(FOLDERS)
            .join(uuid::Uuid::now_v7().to_string());
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path.join("empty"))
            .map_err(unprepared)?;
        Ok(Self(path))
    }

    pub(super) fn empty(&self) -> PathBuf {
        self.0.join("empty")
    }

    pub(super) fn write(&self, name: &str, text: &str) -> Result<PathBuf, ModelError> {
        let path = self.0.join(name);
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .map_err(unprepared)?;
        Ok(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            tracing::warn!(%error, "could not remove an app folder");
        }
    }
}

fn unprepared(error: io::Error) -> ModelError {
    ModelError::Terminal(format!("cannot prepare a private folder: {error}"))
}

pub(crate) struct Group(pub(crate) Child);

impl Group {
    fn pid(&self) -> Option<Pid> {
        self.0
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw)
    }

    fn signal(&self, signal: Signal) {
        if let Some(pid) = self.pid() {
            let _ = kill_process_group(pid, signal);
        }
    }

    fn ended(&self) -> bool {
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        self.pid()
            .is_none_or(|pid| !matches!(waitid(WaitId::Pid(pid), options), Ok(None)))
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}

pub(super) struct App {
    name: &'static str,
    group: Option<Group>,
    input: Option<ChildStdin>,
    output: BufReader<ChildStdout>,
    read: usize,
}

impl App {
    pub(super) fn start(
        name: &'static str,
        program: &Path,
        arguments: &[String],
        variables: &[(&str, &str)],
        folder: &Folder,
    ) -> Result<Self, ModelError> {
        let mut child = Command::new(program)
            .args(arguments)
            .envs(variables.iter().copied())
            .current_dir(folder.empty())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| match error.kind() {
                io::ErrorKind::NotFound => ModelError::Terminal(format!(
                    "{name} is not installed where Ren can find it; install it, then restart Ren \
                     from a terminal where `{}` works",
                    program.display()
                )),
                _ => ModelError::Terminal(format!("cannot start {name}: {error}")),
            })?;
        let (input, output) = (child.stdin.take(), child.stdout.take());
        let group = Some(Group(child));
        let output = output
            .ok_or_else(|| ModelError::Terminal(format!("cannot read what {name} answers")))?;
        Ok(Self {
            name,
            group,
            input,
            output: BufReader::new(output),
            read: 0,
        })
    }

    pub(super) async fn send(&mut self, text: &str) -> Result<(), ModelError> {
        let stopped = || ModelError::transient(format!("{} stopped unexpectedly", self.name));
        let input = self.input.as_mut().ok_or_else(stopped)?;
        input
            .write_all(text.as_bytes())
            .await
            .map_err(|_| stopped())?;
        input.flush().await.map_err(|_| stopped())
    }

    pub(super) fn close(&mut self) {
        self.input = None;
    }

    async fn line(&mut self) -> Result<Option<Vec<u8>>, ModelError> {
        let mut line = Vec::new();
        let count = (&mut self.output)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await
            .map_err(|_| {
                ModelError::Interrupted(format!("lost the connection to {}", self.name))
            })?;
        self.read += count;
        if count > MAX_LINE || self.read > MAX_OUTPUT {
            return Err(ModelError::Terminal(format!(
                "{} sent far more than a reply can hold, so Ren stopped it",
                self.name
            )));
        }
        Ok((count > 0).then_some(line))
    }

    pub(super) async fn event(&mut self) -> Result<Option<Value>, ModelError> {
        while let Some(line) = self.line().await? {
            if line.trim_ascii().is_empty() {
                continue;
            }
            return serde_json::from_slice(&line).map(Some).map_err(|_| {
                ModelError::Interrupted(format!("{} sent something Ren cannot read", self.name))
            });
        }
        Ok(None)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let (Some(group), Ok(runtime)) = (self.group.take(), Handle::try_current()) else {
            return;
        };
        group.signal(Signal::TERM);
        runtime.spawn(async move {
            for _ in 0..ENDING_CHECKS {
                if group.ended() {
                    break;
                }
                time::sleep(ENDING).await;
            }
            drop(group);
        });
    }
}

pub(super) async fn output(
    name: &'static str,
    program: &Path,
    arguments: &[&str],
    folder: &Folder,
) -> Result<Vec<u8>, ModelError> {
    let arguments: Vec<String> = arguments.iter().map(|a| (*a).to_owned()).collect();
    let mut app = App::start(name, program, &arguments, &[], folder)?;
    app.close();
    let mut whole = Vec::new();
    in_time(name, async {
        while let Some(line) = app.line().await? {
            whole.extend_from_slice(&line);
        }
        Ok(())
    })
    .await?;
    Ok(whole)
}

pub(super) async fn in_time<T>(
    name: &str,
    work: impl Future<Output = Result<T, ModelError>>,
) -> Result<T, ModelError> {
    time::timeout(SHORT, work).await.unwrap_or_else(|_| {
        Err(ModelError::transient(format!(
            "{name} did not answer in {} seconds",
            SHORT.as_secs()
        )))
    })
}

pub(super) fn fits(content: &str) -> Result<(), ModelError> {
    match content.len() > MAX_REPLY {
        true => Err(ModelError::Terminal(
            "model response is too large".to_owned(),
        )),
        false => Ok(()),
    }
}

pub(super) fn clipped(text: &str) -> String {
    text.chars().take(super::transport::ERROR_CHARS).collect()
}

pub(super) fn confirmed(
    server: ServerKind,
    agreed: Option<SignIn>,
    now: &AppSignIn,
) -> Result<(), ModelError> {
    if agreed == Some(now.kind) {
        return Ok(());
    }
    let app = server.app().unwrap_or_default();
    let using = server.paid_by(now.kind);
    Err(ModelError::Terminal(match agreed {
        Some(before) => format!(
            "{app} now uses {using}, not {} as you agreed; nothing was sent. Open /model and \
             choose it again if that is what you want",
            server.paid_by(before)
        ),
        None => format!(
            "{app} uses {using}, which you have not agreed to; nothing was sent. Open /model \
             and choose it there"
        ),
    }))
}

pub(crate) async fn list(server: ServerKind, data_dir: &Path) -> Result<ModelList, ModelError> {
    if server != ServerKind::ClaudeCode {
        return Err(ModelError::Terminal("this is not an app".to_owned()));
    }
    let (sign_in, models) =
        claude_code::offered(claude_code::ClaudeCodeModel::PROGRAM.as_ref(), data_dir).await?;
    Ok(ModelList {
        models,
        fetched_at: UNIX_EPOCH.elapsed().map_or(0, |t| t.as_millis() as u64),
        sign_in: Some(sign_in),
    })
}

pub(super) async fn verify(
    settings: &ModelSettings,
    data_dir: &Path,
) -> Result<ModelReport, ModelError> {
    let mut settings = settings.clone();
    let ModelSettings::OpenaiCompatible {
        name,
        context_tokens,
        max_output_tokens,
        server,
        sign_in,
        ..
    } = &mut settings
    else {
        return Err(ModelError::Terminal("a mock is not an app".to_owned()));
    };
    let list = list(*server, data_dir).await?;
    let found = list
        .models
        .iter()
        .find(|m| m.id == name.as_str())
        .ok_or_else(|| {
            ModelError::Terminal(format!(
                "{} does not offer `{}`; press f5 in /model to see what it offers",
                server.app().unwrap_or_default(),
                name.as_str()
            ))
        })?;
    let now = list
        .sign_in
        .ok_or_else(|| ModelError::Terminal("the sign-in is not known".to_owned()))?;
    *sign_in = Some(now.kind);
    *context_tokens = found
        .context_tokens
        .map_or(HOSTED_CONTEXT, |most| most.min(HOSTED_CONTEXT));
    *max_output_tokens = (*max_output_tokens).min(*context_tokens / 4).max(1);
    let findings = vec![
        now.label,
        "its own tools, settings files and add-ons are switched off; only Ren's tools can be used"
            .to_owned(),
        "no reply was asked for, so nothing was used up".to_owned(),
        "unverified: Ren has not been tested with a real sign-in here".to_owned(),
        format!("context window used: {context_tokens} tokens"),
    ];
    Ok(ModelReport { settings, findings })
}

#[cfg(test)]
mod tests;
