//! API keys in the desktop keyring, through libsecret's `secret-tool`.
//! Keys are filed by endpoint, so a stored key is only ever sent where it was saved for.

use crate::secret::Secret;
use protocol::Endpoint;
use std::{io, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command, time};

pub const PROGRAM: &str = "secret-tool";
/// Long enough to type a wallet password.
const TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum CredentialError {
    #[error(
        "no keyring: install libsecret's `secret-tool`, or set the key in an environment variable"
    )]
    Missing,
    #[error(
        "no keyring is running, so nothing can be saved. Start yours, then try again: run \
         `ksecretd &` for KDE, or `gnome-keyring-daemon --start` for GNOME"
    )]
    Stopped,
    #[error("the keyring did not answer: {0}")]
    Keyring(String),
}

fn command(program: &str, action: &str, endpoint: &Endpoint) -> Command {
    let mut command = Command::new(program);
    command.arg(action);
    if action == "store" {
        command.arg(format!("--label=ren API key for {}", endpoint.url()));
    }
    command
        .args(["service", "ren", "endpoint", endpoint.url().as_str()])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

fn failed(error: io::Error) -> CredentialError {
    match error.kind() {
        io::ErrorKind::NotFound => CredentialError::Missing,
        _ => CredentialError::Keyring(error.to_string()),
    }
}

async fn finish(
    mut command: Command,
    input: Option<&Secret>,
) -> Result<std::process::Output, CredentialError> {
    command.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn().map_err(failed)?;
    let run = async move {
        // The key goes over stdin: arguments are visible to other processes.
        if let (Some(secret), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(secret.expose().as_bytes()).await?;
        }
        child.wait_with_output().await
    };
    time::timeout(TIMEOUT, run)
        .await
        .map_err(|_| CredentialError::Keyring("timed out".to_owned()))?
        .map_err(failed)
}

fn refused(said: String) -> CredentialError {
    if said.contains("not activatable") || said.contains("not provided by any .service files") {
        CredentialError::Stopped
    } else {
        CredentialError::Keyring(said)
    }
}

fn complaint(stderr: &[u8]) -> String {
    String::from_utf8_lossy(stderr)
        .chars()
        .take(200)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub async fn store(
    program: &str,
    endpoint: &Endpoint,
    secret: &Secret,
) -> Result<(), CredentialError> {
    let output = finish(command(program, "store", endpoint), Some(secret)).await?;
    if output.status.success() {
        Ok(())
    } else {
        Err(refused(complaint(&output.stderr)))
    }
}

pub async fn put_back(
    program: &str,
    endpoint: &Endpoint,
    earlier: Option<Secret>,
) -> Result<(), CredentialError> {
    let earlier = earlier.unwrap_or_else(|| Secret::new(String::new()));
    store(program, endpoint, &earlier).await
}

/// `None` when nothing is stored for this endpoint.
pub async fn lookup(program: &str, endpoint: &Endpoint) -> Result<Option<Secret>, CredentialError> {
    let output = finish(command(program, "lookup", endpoint), None).await?;
    if output.status.success() {
        let key = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        return Ok((!key.is_empty()).then(|| Secret::new(key)));
    }
    // A missing item is a silent failure; anything said is a broken keyring.
    match complaint(&output.stderr) {
        said if said.is_empty() => Ok(None),
        said => Err(refused(said)),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{fs, os::unix::fs::PermissionsExt};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// A stand-in keyring that files each secret under its last argument.
    pub(crate) const FAKE: &str = r#"#!/bin/sh
dir=$(dirname "$0")
for last; do :; done
name=$(printf %s "$last" | tr -c 'a-z0-9' _)
case $1 in
  store) printf '%s\n' "$@" > "$dir/args"; cat > "$dir/$name" ;;
  lookup) [ -f "$dir/$name" ] && cat "$dir/$name" ;;
esac
"#;

    #[tokio::test]
    async fn keys_are_filed_by_endpoint_and_never_passed_as_arguments() -> TestResult {
        let dir = tempfile::tempdir()?;
        let program = dir.path().join("keyring");
        fs::write(&program, FAKE)?;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
        let program = program.to_str().ok_or("path")?;
        let one = Endpoint::try_from("https://one.example/v1".to_owned())?;
        let two = Endpoint::try_from("https://two.example/v1".to_owned())?;

        assert!(lookup(program, &one).await?.is_none());
        store(program, &one, &Secret::new("sk-private".into())).await?;
        let found = lookup(program, &one).await?.ok_or("stored key")?;
        assert_eq!(found.expose(), "sk-private");
        assert!(lookup(program, &two).await?.is_none());
        for (earlier, left) in [(Some(found), Some("sk-private")), (None, None)] {
            store(program, &one, &Secret::new("sk-mistyped".into())).await?;
            put_back(program, &one, earlier).await?;
            let now = lookup(program, &one).await?;
            assert_eq!(now.as_ref().map(Secret::expose), left);
        }
        assert!(!fs::read_to_string(dir.path().join("args"))?.contains("sk-private"));
        assert!(matches!(
            lookup("/nonexistent/secret-tool", &one).await,
            Err(CredentialError::Missing)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn a_desktop_with_no_keyring_running_is_told_how_to_start_one() -> TestResult {
        let dir = tempfile::tempdir()?;
        let program = dir.path().join("keyring");
        let one = Endpoint::try_from("https://one.example/v1".to_owned())?;
        for said in [
            "The name is not activatable",
            "The name org.freedesktop.secrets was not provided by any .service files",
        ] {
            fs::write(
                &program,
                format!("#!/bin/sh\ncat > /dev/null\necho 'secret-tool: {said}' >&2\nexit 1\n"),
            )?;
            fs::set_permissions(&program, fs::Permissions::from_mode(0o700))?;
            let program = program.to_str().ok_or("path")?;
            let looked = lookup(program, &one).await.err().ok_or("found")?;
            let stored = store(program, &one, &Secret::new("sk-private".into())).await;
            for error in [looked, stored.err().ok_or("stored")?] {
                assert!(error.to_string().contains("ksecretd"), "{error}");
            }
        }
        Ok(())
    }
}
