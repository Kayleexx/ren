use crate::{
    align,
    model::ToolCall,
    quote::{self, Places},
    storage::{Claim, Kept, Latest, Read, needle, unlabelled},
    tool::{self, Sandbox},
};
use protocol::{AgentName, Holding, KeptItem, KeptView, Timestamp};
use regex::Regex;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::LazyLock,
};

const LIMIT: usize = 32 * 1024;
const MOST_COMPARED: usize = 16 * 1024 * 1024;
const CUT: [&str; 3] = [
    "\n[truncated: ",
    "[search stopped at its limit",
    "\n[cut; ask again with `from`]",
];

fn run(sandbox: &Sandbox, name: &str, arguments: serde_json::Value, limit: usize) -> String {
    let call = ToolCall {
        id: String::new(),
        name: name.to_owned(),
        arguments,
        origin: None,
        extra: None,
    };
    tool::execute(sandbox, &call, limit).unwrap_or_else(|error| format!("error: {error}"))
}

fn source(read: &Read) -> String {
    let arguments: serde_json::Value = serde_json::from_str(&read.arguments).unwrap_or_default();
    let text = |key| arguments.get(key).and_then(|value| value.as_str());
    let place = text("path").or(text("url"));
    match (place.filter(|p| !p.is_empty() && *p != "."), text("query")) {
        (Some(place), _) => place.to_owned(),
        (None, Some(query)) => format!("the search for “{query}”"),
        (None, None) => ".".to_owned(),
    }
}

pub(crate) fn folder(sandbox: &Sandbox, arguments: &serde_json::Value) -> Option<String> {
    let path = arguments.get("path").and_then(|path| path.as_str());
    sandbox.names(path.unwrap_or("."))
}

pub(crate) fn same_but_for<'a>(
    sandbox: &Sandbox,
    tool: &str,
    arguments: &str,
    (before, now): (&str, &str),
    edits: impl Iterator<Item = (&'a str, &'a str)>,
) -> bool {
    if before == now {
        return true;
    }
    let arguments = serde_json::from_str(arguments).unwrap_or_default();
    let Some(place) = folder(sandbox, &arguments) else {
        return false;
    };
    let ours: Vec<&str> = edits
        .filter(|(path, after)| {
            (tool != tool::Tool::ReadFile.name() || *path == place) && sandbox.holds(path, after)
        })
        .map(|(path, _)| path)
        .collect();
    if tool == tool::Tool::ReadFile.name()
        || ours.is_empty() && tool != tool::Tool::ListFiles.name()
    {
        return !ours.is_empty();
    }
    let listed: Vec<String> = ours
        .iter()
        .filter_map(|path| {
            let inside = match place.as_str() {
                "." => path,
                folder => path.strip_prefix(folder)?.strip_prefix('/')?,
            };
            Some(match inside.split_once('/') {
                Some((folder, _)) => format!("{folder}/"),
                None => inside.to_owned(),
            })
        })
        .collect();
    let others = |text: &str| -> (Vec<String>, bool) {
        let cut = CUT.iter().filter_map(|cut| text.find(cut)).min();
        let kept = text[..cut.unwrap_or(text.len())]
            .lines()
            .filter(|line| {
                if tool == tool::Tool::ListFiles.name() {
                    !listed.iter().any(|name| name == line)
                        && *line != "(empty)"
                        && !(line.starts_with('[') && line.ends_with(" more entries]"))
                        && !line
                            .strip_suffix('/')
                            .is_some_and(|folder| tool::GENERATED.contains(&folder))
                } else {
                    !line.starts_with("no matches")
                        && !ours.iter().any(|path| {
                            line.strip_prefix(path)
                                .is_some_and(|rest| rest.starts_with(':'))
                        })
                }
            })
            .map(str::to_owned)
            .collect();
        (kept, cut.is_some())
    };
    let ((before, cut_before), (now, cut_now)) = (others(before), others(now));
    if cut_before || cut_now {
        let shown = before.len().min(now.len());
        return before[..shown] == now[..shown];
    }
    before == now
}

fn now(sandbox: &Sandbox, read: &Read, limit: usize) -> String {
    let arguments = serde_json::from_str(&read.arguments).unwrap_or_default();
    run(sandbox, &read.tool, arguments, limit)
}

pub(crate) fn reachable(sandbox: &Sandbox, tool: &str, arguments: &str) -> bool {
    let arguments: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    arguments
        .get("path")
        .and_then(|p| p.as_str())
        .is_none_or(|path| sandbox.reaches(tool, path))
}

pub(crate) fn closed(sandbox: &Sandbox, kept: &Kept) -> Option<String> {
    kept.reads
        .iter()
        .find(|read| !reachable(sandbox, &read.tool, &read.arguments))
        .map(source)
}

pub(crate) fn unread(kept: Kept, place: String, at: Timestamp) -> KeptView {
    KeptView {
        run: kept.run,
        agent: kept.agent,
        holding: Holding::Unproven,
        items: vec![KeptItem {
            id: "answer".to_owned(),
            text: kept.input.clone(),
            holding: Holding::Unproven,
            changed: Vec::new(),
            quote: None,
            by: Vec::new(),
        }],
        input: kept.input,
        checked_at: at,
        unwatched: true,
        auto: false,
        blocked: None,
        unread: Some(place),
    }
}

pub(crate) fn pages(kept: &Kept) -> impl Iterator<Item = &Read> {
    kept.reads.iter().filter(|read| read.tool == "web_fetch")
}

pub(crate) fn still_says(sandbox: &Sandbox, arguments: &str, quote: &str) -> bool {
    let arguments: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let quote = needle(quote);
    let quotes = [quote.as_str()];
    let mut found = Places::new();
    let path = arguments["path"].as_str().unwrap_or_default().to_owned();
    let now = run(sandbox, tool::Tool::ReadFile.name(), arguments, LIMIT);
    quote::again(&mut found, &now, 0, &quotes);
    if found.is_empty() {
        let _ = sandbox.sweep(&path, |text, skip| {
            quote::again(&mut found, text, skip, &quotes);
            found.is_empty()
        });
    }
    !found.is_empty()
}

fn unnumbered<'a>(tool: &str, text: &'a str) -> Cow<'a, str> {
    static NUMBER: LazyLock<Option<Regex>> =
        LazyLock::new(|| Regex::new(r"(?m)^(.*?):[0-9]+(?: \(byte [0-9]+\))?: ").ok());
    match NUMBER.as_ref() {
        Some(number) if tool == "search_files" => number.replace_all(text, "$1: "),
        _ => Cow::Borrowed(text),
    }
}

fn compared(was: &Places, now: &Places) -> Holding {
    if was
        .iter()
        .all(|(place, count)| now.get(place).is_some_and(|found| found >= count))
    {
        Holding::Holds
    } else if now.is_empty() {
        Holding::Broken
    } else {
        Holding::Changed
    }
}

fn partial(read: &Read, now: &str) -> bool {
    let from = serde_json::from_str::<serde_json::Value>(&read.arguments)
        .is_ok_and(|arguments| arguments["from"].as_u64().is_some_and(|from| from > 0));
    from || CUT.iter().any(|cut| now.contains(cut))
}

fn unreadable(read: &Read, now: &str) -> bool {
    read.tool != "web_fetch" && now.starts_with("error: ") && !now.contains(tool::MISSING)
}

fn whole_file(sandbox: &Sandbox, read: &Read) -> (String, bool) {
    let arguments: serde_json::Value = serde_json::from_str(&read.arguments).unwrap_or_default();
    let path = arguments["path"].as_str().unwrap_or_default();
    let mut whole = String::new();
    let read = sandbox.sweep(path, |text, skip| {
        whole.push_str(&text[skip..]);
        whole.len() < MOST_COMPARED
    });
    (whole, read != Ok(false))
}

fn survives(sandbox: &Sandbox, read: &Read, now: &str, quote: &str) -> Option<Holding> {
    let quote = unnumbered(&read.tool, quote);
    let mut forms = [needle(&quote), needle(unlabelled(&quote).unwrap_or(&quote))];
    if read.tool == "search_files" {
        forms.reverse();
    }
    let before = unnumbered(&read.tool, &read.before);
    let was = quote::first(&before, &forms);
    if was.is_empty() {
        return None;
    }
    if read.before == now {
        return Some(Holding::Holds);
    }
    if unreadable(read, now) {
        return Some(Holding::Unproven);
    }
    let file = read.tool == tool::Tool::ReadFile.name();
    let (now, complete) = if file {
        whole_file(sandbox, read)
    } else {
        (
            unnumbered(&read.tool, now).into_owned(),
            !partial(read, now),
        )
    };
    let quotes: BTreeSet<&str> = was.keys().map(|place| place.quote.as_str()).collect();
    let quotes: Vec<&str> = quotes.into_iter().collect();
    let mut found = Places::new();
    quote::again(&mut found, &now, 0, &quotes);
    let lines: Vec<&str> = was.keys().map(|place| place.lines.as_str()).collect();
    let in_place = || {
        if read.tool == "search_files" {
            align::in_order(&before, &now, &lines)
        } else {
            align::in_place(&before, &now, &lines, file && from_the_middle(read))
        }
    };
    Some(match compared(&was, &found) {
        Holding::Holds if in_place() => Holding::Holds,
        Holding::Broken if complete && !quotes.iter().all(|q| quote::restyled(&now, q)) => {
            Holding::Broken
        }
        _ => Holding::Changed,
    })
}

fn from_the_middle(read: &Read) -> bool {
    let arguments: serde_json::Value = serde_json::from_str(&read.arguments).unwrap_or_default();
    arguments["offset"].as_u64().is_some_and(|line| line > 1)
        || arguments["byte"].as_u64().is_some_and(|byte| byte > 0)
}

fn checked(sandbox: &Sandbox, reads: &[(&Read, String)], path: &str, text: &str) -> Holding {
    let shown = run(
        sandbox,
        "search_files",
        serde_json::json!({ "path": path, "query": text }),
        LIMIT,
    );
    if !tool::matched(&shown, text) {
        return Holding::Broken;
    }
    let label = format!("{path}: ");
    let mut was = BTreeSet::new();
    for (read, _) in reads {
        let arguments: serde_json::Value =
            serde_json::from_str(&read.arguments).unwrap_or_default();
        let before = unnumbered(&read.tool, &read.before);
        let named = read.tool == "read_file" && arguments["path"] == path;
        let lines = before.lines().filter_map(|line| {
            if named {
                Some(line)
            } else {
                line.strip_prefix(&label)
            }
        });
        was.extend(
            lines
                .filter(|line| quote::contains_whole(line, text))
                .map(needle),
        );
    }
    let same = shown
        .lines()
        .filter_map(|line| line.split_once(": "))
        .filter(|(_, line)| quote::contains_whole(line, text))
        .any(|(_, line)| was.iter().any(|before| before.contains(&needle(line))));
    let moved = reads.iter().any(|(read, now)| {
        let arguments: serde_json::Value =
            serde_json::from_str(&read.arguments).unwrap_or_default();
        read.tool == "read_file"
            && arguments["path"] == path
            && survives(sandbox, read, now, text) == Some(Holding::Changed)
    });
    if was.is_empty() || same && !moved {
        Holding::Holds
    } else {
        Holding::Changed
    }
}

fn editors(
    sandbox: &Sandbox,
    reads: &[&&(&Read, String)],
    check: Option<&str>,
    latest: &[Latest],
) -> Vec<AgentName> {
    let mut found: Vec<AgentName> = Vec::new();
    let mut add = |edit: &Latest| {
        if !found.contains(&edit.agent) {
            found.push(edit.agent.clone());
        }
    };
    for (read, now) in reads.iter().map(|read| **read) {
        let arguments = serde_json::from_str(&read.arguments).unwrap_or_default();
        let place = folder(sandbox, &arguments);
        let touched: Vec<&Latest> = latest
            .iter()
            .filter(|edit| {
                if read.tool == tool::Tool::ReadFile.name() {
                    return place.as_ref() == Some(&edit.path);
                }
                let shown = |text: &str| text.lines().any(|line| line.starts_with(&edit.path));
                shown(&read.before) || shown(now)
            })
            .collect();
        let edits = touched.iter().map(|edit| (&*edit.path, &*edit.after));
        let seen = (&*read.before, &**now);
        if touched.is_empty() || !same_but_for(sandbox, &read.tool, &read.arguments, seen, edits) {
            return Vec::new();
        }
        touched.into_iter().for_each(&mut add);
    }
    if let Some(path) = check {
        match latest.iter().find(|edit| edit.path == path) {
            Some(edit) if sandbox.holds(path, &edit.after) => add(edit),
            _ => return Vec::new(),
        }
    }
    found
}

fn judge(
    sandbox: &Sandbox,
    claim: &Claim,
    reads: &[(&Read, String)],
    latest: &[Latest],
) -> KeptItem {
    let cited: Vec<&(&Read, String)> = reads
        .iter()
        .filter(|(read, _)| {
            claim.cited.contains(&read.call)
                || read
                    .under
                    .as_ref()
                    .is_some_and(|under| claim.cited.contains(under))
        })
        .collect();
    let differ: Vec<_> = cited
        .iter()
        .filter(|(read, now)| read.before != *now)
        .collect();
    let mut changed: Vec<String> = differ.iter().map(|(read, _)| source(read)).collect();
    changed.dedup();
    let mut shown = claim.quotes.iter().chain(&claim.noted).next();
    let holding = if let Some((path, contains)) = &claim.check {
        let holding = checked(sandbox, reads, path, contains);
        if holding != Holding::Holds && !changed.contains(path) {
            changed.push(path.clone());
        }
        holding
    } else if cited.is_empty() {
        Holding::Unproven
    } else if changed.is_empty() {
        Holding::Holds
    } else {
        let mut worst = None;
        for quote in claim.quotes.iter().chain(&claim.noted) {
            let found = cited
                .iter()
                .filter_map(|(read, now)| survives(sandbox, read, now, quote))
                .reduce(|one, other| if one == other { one } else { Holding::Changed });
            if found > worst {
                worst = found;
                shown = Some(quote);
            }
        }
        if worst.is_none() {
            shown = None;
        }
        let failed = || {
            cited
                .iter()
                .all(|(r, now)| r.before == *now || unreadable(r, now))
        };
        worst.unwrap_or_else(|| {
            if failed() {
                Holding::Unproven
            } else {
                Holding::Changed
            }
        })
    };
    KeptItem {
        id: claim.id.clone(),
        text: claim.text.clone(),
        holding,
        changed,
        quote: shown.map(|quote| unlabelled(quote).unwrap_or(quote).to_owned()),
        by: if matches!(holding, Holding::Broken | Holding::Changed) {
            let check = claim.check.as_ref().map(|(path, _)| path.as_str());
            editors(sandbox, &differ, check, latest)
        } else {
            Vec::new()
        },
    }
}

pub(crate) type Seen = BTreeMap<(usize, String, String), String>;

pub(crate) fn check(
    sandbox: &Sandbox,
    kept: Kept,
    seen: &mut Seen,
    latest: &[Latest],
    at: Timestamp,
) -> KeptView {
    let reads: Vec<(&Read, String)> = kept
        .reads
        .iter()
        .map(|read| {
            let result = seen
                .entry((kept.limit, read.tool.clone(), read.arguments.clone()))
                .or_insert_with(|| now(sandbox, read, kept.limit));
            let own = read.edited.iter().map(|edit| (&*edit.path, &*edit.after));
            let seen = (&*read.before, &**result);
            if same_but_for(sandbox, &read.tool, &read.arguments, seen, own) {
                return (read, read.before.clone());
            }
            (read, result.clone())
        })
        .collect();
    let items: Vec<KeptItem> = kept
        .claims
        .iter()
        .map(|claim| judge(sandbox, claim, &reads, latest))
        .collect();
    let unread = reads
        .iter()
        .find(|(read, now)| read.before != *now && unreadable(read, now))
        .filter(|_| items.iter().any(|item| item.holding == Holding::Unproven))
        .map(|(read, _)| source(read));
    KeptView {
        run: kept.run,
        agent: kept.agent,
        input: kept.input,
        holding: items
            .iter()
            .map(|item| item.holding)
            .max()
            .unwrap_or(Holding::Unproven),
        items,
        unwatched: false,
        auto: false,
        blocked: None,
        unread,
        checked_at: at,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::RunId;

    #[test]
    fn a_changed_page_is_named_by_its_address() {
        let read = Read {
            call: "c1".to_owned(),
            under: None,
            tool: "web_fetch".to_owned(),
            arguments: r#"{"url":"http://example.org/release"}"#.to_owned(),
            before: String::new(),
            edited: Vec::new(),
        };
        assert_eq!(source(&read), "http://example.org/release");

        let search = |arguments: &str| {
            source(&Read {
                arguments: arguments.to_owned(),
                ..read.clone()
            })
        };
        assert_eq!(search(r#"{"query":"timeout"}"#), "the search for “timeout”");
        assert_eq!(search(r#"{"query":"x","path":"."}"#), "the search for “x”");
        assert_eq!(search(r#"{"query":"x","path":"src"}"#), "src");
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Place {
        _temp: tempfile::TempDir,
        file: std::path::PathBuf,
        sandbox: Sandbox,
    }

    fn place(text: &str) -> Result<Place, std::io::Error> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("work");
        std::fs::create_dir_all(&root)?;
        let file = root.join("app.conf");
        std::fs::write(&file, text)?;
        Ok(Place {
            sandbox: Sandbox::new(root, temp.path().join("data")),
            _temp: temp,
            file,
        })
    }

    fn answer(place: &Place, tool: &str, arguments: serde_json::Value, quote: &str) -> Kept {
        Kept {
            run: RunId::new(uuid::Uuid::from_u128(1)),
            agent: AgentName::main(),
            input: "what is the timeout".to_owned(),
            limit: LIMIT,
            reads: vec![Read {
                call: "c1".to_owned(),
                under: None,
                tool: tool.to_owned(),
                before: run(&place.sandbox, tool, arguments.clone(), LIMIT),
                arguments: arguments.to_string(),
                edited: Vec::new(),
            }],
            claims: vec![Claim {
                id: "r1".to_owned(),
                text: "the timeout".to_owned(),
                cited: vec!["c1".to_owned()],
                quotes: vec![quote.to_owned()],
                noted: Vec::new(),
                check: None,
            }],
        }
    }

    fn holding(place: &Place, kept: &Kept, now: &str) -> Result<Holding, std::io::Error> {
        std::fs::write(&place.file, now)?;
        Ok(check(
            &place.sandbox,
            kept.clone(),
            &mut Seen::new(),
            &[],
            Timestamp(0),
        )
        .holding)
    }

    #[test]
    fn a_longer_number_or_a_switched_off_line_is_not_the_quoted_one() -> TestResult {
        let was = "[server]\ntimeout = 30\nretries = 2\n";
        let place = place(was)?;
        let read = serde_json::json!({ "path": "app.conf" });
        let search = serde_json::json!({ "query": "timeout" });
        for (tool, arguments, quote) in [
            ("read_file", &read, "timeout = 30"),
            ("read_file", &read, "timeout = 3"),
            ("search_files", &search, "timeout = 30"),
            ("search_files", &search, "app.conf:2: timeout = 30"),
        ] {
            std::fs::write(&place.file, was)?;
            let kept = answer(&place, tool, arguments.clone(), quote);
            for (line, wanted) in [
                ("timeout  =  30", Holding::Holds),
                ("timeout = 300", Holding::Broken),
                ("timeout = 30.5", Holding::Broken),
                ("read_timeout = 30", Holding::Broken),
                ("# timeout = 30", Holding::Changed),
                ("not timeout = 30", Holding::Changed),
                ("timeout = 30 # until May", Holding::Changed),
            ] {
                let now = format!("# new\n\n[server]\n{line}\nretries = 3\n");
                let found = holding(&place, &kept, &now)?;
                assert_eq!(found, wanted, "{tool} {quote}: {line}");
            }
        }
        Ok(())
    }

    #[test]
    fn the_quoted_words_somewhere_else_in_the_file_prove_nothing() -> TestResult {
        let read = serde_json::json!({ "path": "app.conf" });
        let part = serde_json::json!({ "path": "app.conf", "offset": 2, "limit": 2 });
        let search = serde_json::json!({ "query": "timeout" });
        for (was, now) in [
            (
                "[server]\ntimeout = 30\nretries = 2\n[client]\ntimeout = 10\nretries = 2\n",
                "[server]\ntimeout = 60\nretries = 2\n[client]\ntimeout = 30\nretries = 2\n",
            ),
            (
                "server:\n  timeout = 30\nclient:\n  timeout = 10\n",
                "server:\n  timeout = 60\nclient:\n  timeout = 30\n",
            ),
        ] {
            let place = place(was)?;
            for (tool, arguments) in [
                ("read_file", &read),
                ("read_file", &part),
                ("search_files", &search),
            ] {
                std::fs::write(&place.file, was)?;
                let kept = answer(&place, tool, arguments.clone(), "timeout = 30");
                let found = holding(&place, &kept, now)?;
                assert_eq!(found, Holding::Changed, "{tool} {arguments} {now}");
                let above = format!("# one\n# two\n{was}");
                let found = holding(&place, &kept, &above)?;
                let short = arguments == &part;
                assert!(found == Holding::Holds || short, "{tool} {arguments}");
                assert_ne!(found, Holding::Broken);
            }
        }
        Ok(())
    }

    #[test]
    fn a_change_of_layout_alone_is_not_called_untrue() -> TestResult {
        let was = "# Limits\n\n- The limit is 250 users.\n";
        let place = place(was)?;
        let read = serde_json::json!({ "path": "app.conf" });
        let kept = answer(&place, "read_file", read, "- The limit is 250 users.");
        for (now, wanted) in [
            ("* The limit is 250 users.", Holding::Changed),
            ("- The limit is **250** users.", Holding::Changed),
            ("- The limit is **500** users.", Holding::Broken),
        ] {
            assert_eq!(holding(&place, &kept, now)?, wanted, "{now}");
        }
        Ok(())
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_called_untrue() -> TestResult {
        use std::os::unix::fs::PermissionsExt;
        let place = place("timeout = 30\n")?;
        let read = serde_json::json!({ "path": "app.conf" });
        let kept = answer(&place, "read_file", read, "timeout = 30");
        std::fs::set_permissions(&place.file, std::fs::Permissions::from_mode(0o000))?;
        if std::fs::read(&place.file).is_ok() {
            return Ok(());
        }
        let view = check(
            &place.sandbox,
            kept.clone(),
            &mut Seen::new(),
            &[],
            Timestamp(0),
        );
        assert_eq!(view.holding, Holding::Unproven);
        assert_eq!(view.unread.as_deref(), Some("app.conf"));
        std::fs::remove_file(&place.file)?;
        let view = check(&place.sandbox, kept, &mut Seen::new(), &[], Timestamp(0));
        assert_eq!(view.holding, Holding::Broken);
        Ok(())
    }

    #[test]
    fn a_cache_folder_appearing_is_not_a_change() -> TestResult {
        let place = place("timeout = 30\n")?;
        let listed = serde_json::json!({});
        let kept = answer(&place, "list_files", listed, "what is here");
        let folder = place.file.parent().ok_or("no folder")?;
        std::fs::create_dir(folder.join("__pycache__"))?;
        let view = check(
            &place.sandbox,
            kept.clone(),
            &mut Seen::new(),
            &[],
            Timestamp(0),
        );
        assert!(view.items.iter().all(|i| i.changed.is_empty()), "{view:?}");
        std::fs::write(folder.join("new.conf"), "x")?;
        let view = check(&place.sandbox, kept, &mut Seen::new(), &[], Timestamp(0));
        assert!(view.items.iter().any(|i| !i.changed.is_empty()), "{view:?}");
        Ok(())
    }

    #[test]
    fn one_of_two_equal_lines_changing_is_not_passed_over() -> TestResult {
        let place = place("[a]\ntimeout = 30\n[b]\ntimeout = 30\n")?;
        let read = serde_json::json!({ "path": "app.conf" });
        let kept = answer(&place, "read_file", read, "timeout = 30");
        let now = "[a]\ntimeout = 300\n[b]\ntimeout = 30\n";
        assert_eq!(holding(&place, &kept, now)?, Holding::Changed);
        Ok(())
    }

    #[test]
    fn a_goal_check_needs_the_whole_value_on_an_unchanged_line() -> TestResult {
        let place = place("timeout = 30\n")?;
        let read = serde_json::json!({ "path": "app.conf" });
        let mut kept = answer(&place, "read_file", read, "timeout = 30");
        kept.claims[0].check = Some(("app.conf".to_owned(), "timeout = 30".to_owned()));
        for (now, wanted) in [
            ("first = 1\ntimeout = 30\n", Holding::Holds),
            ("timeout = 300\n", Holding::Broken),
            ("# timeout = 30\n", Holding::Changed),
            ("retries = 2\n", Holding::Broken),
        ] {
            assert_eq!(holding(&place, &kept, now)?, wanted, "{now}");
        }
        Ok(())
    }

    #[test]
    fn a_quote_that_moved_out_of_the_part_first_read_is_found() -> TestResult {
        let was = "one\ntwo\ntimeout = 30\nfour\n";
        let place = place(was)?;
        let line = serde_json::json!({ "path": "app.conf", "offset": 3, "limit": 1 });
        let line = answer(&place, "read_file", line, "timeout = 30");
        let part = serde_json::json!({ "path": "app.conf", "offset": 2, "limit": 3 });
        let kept = answer(&place, "read_file", part, "timeout = 30");
        let above = "added\n".repeat(50);
        let moved = holding(&place, &kept, &format!("{above}{was}"))?;
        assert_eq!(moved, Holding::Holds);
        let alone = holding(&place, &line, &format!("{above}{was}"))?;
        assert_eq!(
            alone,
            Holding::Changed,
            "one line does not say where it was"
        );
        let changed = was.replace("30", "300");
        let changed = holding(&place, &kept, &format!("{above}{changed}"))?;
        assert_eq!(changed, Holding::Broken);

        std::fs::write(&place.file, was)?;
        let whole = serde_json::json!({ "path": "app.conf" });
        let kept = answer(&place, "read_file", whole, "timeout = 30");
        for lines in [20_000, 400_000] {
            let filler = "added\n".repeat(lines);
            let grown = holding(&place, &kept, &format!("{filler}{was}{filler}"))?;
            assert_eq!(grown, Holding::Holds, "{lines}");
            let gone = holding(&place, &kept, &format!("{filler}{filler}"))?;
            assert_eq!(gone, Holding::Broken, "{lines}");
        }
        Ok(())
    }

    #[test]
    fn a_moved_line_with_a_hidden_password_is_compared_as_it_was_shown() -> TestResult {
        let was = "password = \"hunter2-Zx81q\" timeout = 30\n";
        let place = place(was)?;
        let whole = serde_json::json!({ "path": "app.conf" });
        let kept = answer(&place, "read_file", whole, "timeout = 30");
        assert!(!kept.reads[0].before.contains("hunter2"));
        let filler = "added\n".repeat(400_000);
        for above in ["added\n", filler.as_str()] {
            let found = holding(&place, &kept, &format!("{above}{was}"))?;
            assert_eq!(found, Holding::Holds);
        }
        Ok(())
    }

    #[test]
    fn a_note_is_rechecked_in_the_whole_file_and_by_whole_values() -> TestResult {
        let place = place("timeout = 30\n")?;
        let part = r#"{"path":"app.conf","offset":1,"limit":1}"#;
        for (now, wanted) in [
            ("timeout = 30\n", true),
            ("added\ntimeout = 30\n", true),
            ("timeout = 300\n", false),
        ] {
            std::fs::write(&place.file, now)?;
            let found = still_says(&place.sandbox, part, "timeout = 30");
            assert_eq!(found, wanted, "{now}");
        }
        Ok(())
    }
}
