//! Copying text: a desktop clipboard tool, then tmux, then the terminal itself (OSC 52).

use std::{io::Write, process::Stdio, time::Duration};
use tokio::{io::AsyncWriteExt, process::Command};

const TOOL_TIMEOUT: Duration = Duration::from_secs(2);

// Control characters could act when pasted into a terminal.
pub(super) fn pasteable(text: &str) -> String {
    text.chars()
        .filter(|c| matches!(c, '\n' | '\t') || !c.is_control())
        .collect()
}

// Over SSH the desktop tools would fill the wrong machine.
fn tools(env: impl Fn(&str) -> bool) -> Vec<(&'static str, &'static [&'static str])> {
    let mut tools: Vec<(&str, &[&str])> = Vec::new();
    if !env("SSH_CONNECTION") {
        if env("WAYLAND_DISPLAY") {
            tools.push(("wl-copy", &[]));
        }
        if env("DISPLAY") {
            tools.push(("xclip", &["-selection", "clipboard"]));
            tools.push(("xsel", &["--clipboard", "--input"]));
        }
    }
    if env("TMUX") {
        tools.push(("tmux", &["load-buffer", "-w", "-"]));
    }
    tools
}

async fn pipe(program: &str, arguments: &[&str], text: &str) -> bool {
    let child = Command::new(program)
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn();
    let Ok(mut child) = child else {
        return false;
    };
    let run = async {
        let mut input = child.stdin.take()?;
        input.write_all(text.as_bytes()).await.ok()?;
        drop(input);
        child.wait().await.ok()
    };
    tokio::time::timeout(TOOL_TIMEOUT, run)
        .await
        .ok()
        .flatten()
        .is_some_and(|status| status.success())
}

pub(super) async fn copy(text: &str, terminal: &mut impl Write) -> String {
    let text = pasteable(text);
    let lines = text.lines().count();
    for (program, arguments) in tools(|name| std::env::var_os(name).is_some()) {
        if pipe(program, arguments, &text).await {
            return format!("copied {}", super::kit::many(lines, "line"));
        }
    }
    let sequence = format!("\x1b]52;c;{}\x07", base64(text.as_bytes()));
    match terminal
        .write_all(sequence.as_bytes())
        .and_then(|()| terminal.flush())
    {
        Ok(()) => format!(
            "sent {} to the terminal's clipboard",
            super::kit::many(lines, "line")
        ),
        Err(error) => format!("could not copy: {error}"),
    }
}

pub(super) fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let [a, b, c] = [0, 1, 2].map(|i| chunk.get(i).copied().unwrap_or(0));
        let value = u32::from_be_bytes([0, a, b, c]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(TABLE[(value >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_route_encodes_correctly_and_remote_sessions_skip_desktop_tools() {
        for (plain, encoded) in [("", ""), ("a", "YQ=="), ("ab", "YWI="), ("abc", "YWJj")] {
            assert_eq!(base64(plain.as_bytes()), encoded);
        }
        let remote = tools(|name| matches!(name, "SSH_CONNECTION" | "WAYLAND_DISPLAY" | "TMUX"));
        assert_eq!(remote.iter().map(|t| t.0).collect::<Vec<_>>(), ["tmux"]);
        assert_eq!(pasteable("a\u{1b}[31m\tb\r\n"), "a[31m\tb\n");
    }
}
