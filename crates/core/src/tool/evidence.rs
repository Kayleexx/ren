use crate::{
    clock::{Clock, SystemClock},
    resource::Governor,
    tool::Sandbox,
};
use protocol::Timestamp;
use sha2::{Digest, Sha256};
use std::{fmt::Write, path::Path, process::Stdio, time::Duration};
use tokio::{io::AsyncReadExt, process::Command};

const MAX_BYTES: u64 = 2 * 1024 * 1024;
pub(crate) const LIMIT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) enum Target {
    File(String),
    Git { commit: String, path: String },
}

#[derive(Debug)]
pub(crate) struct Observation {
    pub(crate) locator: String,
    pub(crate) digest: String,
    pub(crate) at: Timestamp,
}

pub(crate) fn target(content: &str) -> Result<Option<Target>, String> {
    let mut sources = content
        .lines()
        .filter_map(|line| line.strip_prefix("graph-evidence: "));
    let Some(source) = sources.next() else {
        return Ok(None);
    };
    if sources.next().is_some() || source.len() > 512 || source.chars().any(char::is_control) {
        return Err("a graph note can carry one bounded evidence locator".to_owned());
    }
    if let Some(path) = source.strip_prefix("file ").filter(|path| !path.is_empty()) {
        return Ok(Some(Target::File(path.to_owned())));
    }
    if let Some((commit, path)) = source
        .strip_prefix("git ")
        .and_then(|rest| rest.split_once(' '))
        && object_id(commit)
        && !path.is_empty()
    {
        return Ok(Some(Target::Git {
            commit: commit.to_ascii_lowercase(),
            path: path.to_owned(),
        }));
    }
    Err("graph-evidence expects file <workspace path> or git <full commit ID> <path>".to_owned())
}

fn object_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64) && text.bytes().all(|byte| byte.is_ascii_hexdigit())
}

impl Target {
    pub(crate) async fn observe(
        self,
        sandbox: Sandbox,
        governor: &Governor,
    ) -> Result<Observation, String> {
        let (locator, bytes) = match self {
            Self::File(path) => {
                governor
                    .run_tool(LIMIT, move || {
                        let (_, relative) = sandbox.evidence_path(&path)?;
                        Ok::<_, String>((
                            format!("file {}", relative.display()),
                            sandbox.evidence_bytes(&relative)?,
                        ))
                    })
                    .await??
            }
            Self::Git { commit, path } => {
                let _slot = governor.tool().await;
                let (root, relative) = sandbox.evidence_path(&path)?;
                let repository = root.join(".git");
                let metadata =
                    tokio::task::spawn_blocking(move || std::fs::symlink_metadata(repository))
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|_| {
                            "Git evidence needs a repository at the workspace root".to_owned()
                        })?;
                if !metadata.is_dir() {
                    return Err("Git evidence needs a repository at the workspace root".to_owned());
                }
                let kind = git(root, &["cat-file", "-t", &commit]).await?;
                if kind != b"commit\n" {
                    return Err("Git evidence needs a full commit object ID".to_owned());
                }
                let literal = format!(":(literal){}", relative.display());
                let entry = git(
                    root,
                    &["ls-tree", "-z", "--full-tree", &commit, "--", &literal],
                )
                .await?;
                let header = entry
                    .split(|byte| *byte == b'\t')
                    .next()
                    .unwrap_or_default();
                let mut fields = std::str::from_utf8(header)
                    .map_err(|error| error.to_string())?
                    .split_whitespace();
                if !matches!(fields.next(), Some("100644" | "100755"))
                    || fields.next() != Some("blob")
                {
                    return Err("Git evidence must name a regular tracked file".to_owned());
                }
                let blob = fields
                    .next()
                    .filter(|value| object_id(value))
                    .ok_or("invalid Git blob ID")?;
                (
                    format!("git {commit} {} (blob {blob})", relative.display()),
                    git(root, &["cat-file", "blob", blob]).await?,
                )
            }
        };
        let mut digest = String::with_capacity(64);
        for byte in Sha256::digest(bytes) {
            write!(&mut digest, "{byte:02x}").map_err(|error| error.to_string())?;
        }
        Ok(Observation {
            locator,
            digest,
            at: SystemClock.now(),
        })
    }
}

async fn git(root: &Path, arguments: &[&str]) -> Result<Vec<u8>, String> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
    let mut child = Command::new("git")
        .env_clear()
        .env("PATH", path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root)
        .arg("--git-dir=.git")
        .args(["-c", "protocol.allow=never", "-c", "core.fsmonitor=false"])
        .args(arguments)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("cannot read Git evidence: {error}"))?;
    let stdout = child
        .stdout
        .take()
        .ok_or("cannot read Git evidence output")?;
    let mut bytes = Vec::new();
    stdout
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err("Git evidence exceeds 2 MiB".to_owned());
    }
    if !child
        .wait()
        .await
        .map_err(|error| error.to_string())?
        .success()
    {
        return Err("Git could not read the requested object".to_owned());
    }
    Ok(bytes)
}
