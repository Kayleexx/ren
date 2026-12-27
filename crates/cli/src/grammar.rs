//! Deterministic shorthand: rewrites `ren "task"` and `ren @name "task"` into `ren run`.

use protocol::RunId;
use std::ffi::OsString;

/// First words that are always commands, never tasks.
const RESERVED: [&str; 21] = [
    "run",
    "goal",
    "continue",
    "ask",
    "new",
    "team",
    "work",
    "check",
    "settings",
    "doctor",
    "memory",
    "stop",
    "inspect",
    "apply",
    "discard",
    "shutdown",
    "approve",
    "deny",
    "resolve",
    "permissions",
    "completions",
];
const RENAMED: [(&str, &str); 4] = [
    ("objective", "ren goal <task>"),
    ("resume", "ren continue"),
    ("keep", "ren check --keep <task>"),
    ("open", "ren @name"),
];
const VALUE_OPTIONS: [&str; 3] = ["--data-dir", "--config", "--workspace"];
const FLAGS: [&str; 7] = [
    "--json",
    "--plain",
    "--no-color",
    "--help",
    "-h",
    "--version",
    "-V",
];

/// Consumes a global option at `index`, returning how many arguments it covers.
fn global(arguments: &[OsString], index: usize) -> Option<usize> {
    let text = arguments.get(index)?.to_str()?;
    if FLAGS.contains(&text) {
        return Some(1);
    }
    if VALUE_OPTIONS.contains(&text) {
        return Some(if index + 1 < arguments.len() { 2 } else { 1 });
    }
    VALUE_OPTIONS
        .iter()
        .any(|option| {
            text.strip_prefix(option)
                .is_some_and(|v| v.starts_with('='))
        })
        .then_some(1)
}

const NOT_COMMANDS: &[&str] = &[
    "agents",
    "config",
    "daemon",
    "delete",
    "exit",
    "forget",
    "health",
    "history",
    "info",
    "init",
    "install",
    "list",
    "log",
    "login",
    "logs",
    "ls",
    "model",
    "models",
    "pause",
    "pet",
    "ping",
    "ps",
    "quit",
    "remove",
    "restart",
    "serve",
    "sessions",
    "setup",
    "show",
    "start",
    "status",
    "tasks",
    "uninstall",
    "update",
    "upgrade",
    "version",
    "whoami",
];

pub(crate) type Rewritten = (Vec<OsString>, Option<String>);

pub(crate) fn rewrite(arguments: Vec<OsString>) -> Result<Rewritten, String> {
    let mut first = 1;
    while let Some(width) = global(&arguments, first) {
        first += width;
    }
    let Some(word) = arguments.get(first) else {
        return Ok((arguments, None));
    };
    let literal = word == "--";
    let text = word.to_str().ok_or("arguments must be UTF-8")?;
    // Unknown flags and commands are left for the parser to report.
    if !literal && (RESERVED.contains(&text) || text == "help" || text.starts_with('-')) {
        return Ok((arguments, None));
    }
    if let Some((old, new)) = RENAMED.iter().find(|(old, _)| *old == text) {
        return Err(format!("`ren {old}` is now `{new}`"));
    }

    let mut options = arguments[..first].to_vec();
    let mut agent = "main".to_owned();
    let mut index = first;
    let mut words = Vec::new();
    let mut named = false;
    if let Some(mention) = text.strip_prefix('@') {
        let (name, rest) = mention
            .split_once(char::is_whitespace)
            .unwrap_or((mention, ""));
        if !name.contains(['.', '/', '#']) {
            if name.is_empty() {
                return Err("missing agent name after @".to_owned());
            }
            agent = name.to_owned();
            named = true;
            index += 1;
            if !rest.trim().is_empty() {
                words.push(rest.trim().into());
            }
        }
    }
    let mut options_ended = false;
    while let Some(argument) = arguments.get(index) {
        let argument_text = argument.to_str().ok_or("arguments must be UTF-8")?;
        if !options_ended && argument_text == "--" {
            options_ended = true;
        } else if !options_ended && argument_text.starts_with('-') && argument_text.len() > 1 {
            let width = global(&arguments, index)
                .ok_or_else(|| format!("unknown option {argument_text}; use -- before the task"))?;
            options.extend_from_slice(&arguments[index..index + width]);
            index += width;
            continue;
        } else {
            words.push(argument.clone());
        }
        index += 1;
    }
    if words.is_empty() {
        if named {
            return Ok((options, Some(agent)));
        }
        return Err("missing task".to_owned());
    }
    if !literal && !named && words.len() == 1 && NOT_COMMANDS.contains(&text) {
        return Err(format!(
            "there is no `{text}` command; to say it to @main, use `ren -- {text}`"
        ));
    }
    let task_id = |word: &OsString| word.to_str().is_some_and(|w| w.parse::<RunId>().is_ok());
    if !literal && !named && words.len() == 2 && words.last().is_some_and(task_id) {
        return Err(format!(
            "there is no `{text}` command for a task; `ren help` lists them, `ren stop <id>` cancels one"
        ));
    }
    options.extend(["run".into(), agent.into(), "--".into()]);
    options.extend(words);
    Ok((options, None))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &[&str]) -> Result<Vec<String>, String> {
        let arguments = std::iter::once("ren").chain(line.iter().copied());
        let (rewritten, open_on) = rewrite(arguments.map(OsString::from).collect())?;
        Ok(rewritten
            .into_iter()
            .chain(open_on.map(|agent| format!("open:{agent}").into()))
            .skip(1)
            .map(|a| a.to_string_lossy().into_owned())
            .collect())
    }

    #[test]
    fn shorthand_becomes_an_explicit_run() -> Result<(), String> {
        assert_eq!(
            run(&["fix", "the bug"])?,
            ["run", "main", "--", "fix", "the bug"]
        );
        assert_eq!(
            run(&["@sora", "比較する"])?,
            ["run", "sora", "--", "比較する"]
        );
        assert_eq!(run(&["@sora"])?, ["open:sora"]);
        assert_eq!(run(&["@sora fix it"])?, ["run", "sora", "--", "fix it"]);
        assert_eq!(
            run(&["@Cargo.toml", "explain"])?,
            ["run", "main", "--", "@Cargo.toml", "explain"]
        );
        assert_eq!(run(&["--", "memory"])?, ["run", "main", "--", "memory"]);
        assert_eq!(run(&["ask", "@sora", "hi"])?, ["ask", "@sora", "hi"]);
        assert_eq!(
            run(&["--", "@sora", "-x"])?,
            ["run", "main", "--", "@sora", "-x"]
        );
        assert_eq!(
            run(&["@sora", "--", "--help"])?,
            ["run", "sora", "--", "--help"]
        );
        assert_eq!(
            run(&["--workspace", "memory", "hi", "--json"])?,
            ["--workspace", "memory", "--json", "run", "main", "--", "hi"]
        );
        Ok(())
    }

    #[test]
    fn commands_flags_and_mistakes_are_not_tasks() -> Result<(), String> {
        for line in [
            &["memory"][..],
            &["new"],
            &["run", "main"],
            &["--bogus"],
            &[],
        ] {
            assert_eq!(run(line)?, line, "{line:?}");
        }
        for line in [&["@", "x"][..], &["hi", "--bogus"], &["--"]] {
            assert!(run(line).is_err(), "{line:?}");
        }
        Ok(())
    }

    #[test]
    fn a_renamed_command_says_its_new_name() {
        for (old, new) in RENAMED {
            assert!(run(&[old, "x"]).is_err_and(|error| error.contains(new)));
            assert!(run(&["--", old]).is_ok());
        }
    }

    #[test]
    fn a_single_word_that_looks_like_a_command_is_not_sent_to_a_model() {
        for word in [
            "status", "start", "version", "health", "ping", "ls", "show", "log", "whoami",
        ] {
            assert!(run(&[word]).is_err_and(|error| error.contains("ren -- ")));
        }
        for said in [
            &["--", "status"][..],
            &["@main", "status"],
            &["status", "of", "x"],
            &["hello"],
        ] {
            assert!(run(said).is_ok(), "{said:?}");
        }
        let id = "01a29d80-1c38-73f3-ad4b-3b39f5755612";
        assert!(run(&["cancel", id]).is_err_and(|error| error.contains("ren stop")));
        assert!(run(&["--", "cancel", id]).is_ok());
    }
}
