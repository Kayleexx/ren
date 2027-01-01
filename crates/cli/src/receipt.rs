use crate::tui::grouped;
use protocol::{Basis, CheckResult, Cost, DraftView, Mark, ProofView, ReceiptItem};

pub(crate) fn said_by(basis: Basis) -> &'static str {
    match basis {
        Basis::You => "quotes you",
        Basis::Rule => "quotes your rule",
        Basis::Agent => "",
        Basis::Seen => "Ren saw",
    }
}

pub(crate) fn mark(item: &ReceiptItem) -> &'static str {
    match item.mark {
        Some(Mark::Serious) => "!!",
        Some(Mark::Risk) => "!",
        Some(Mark::Unclear) => "?",
        None => " ",
    }
}

pub(crate) fn details(item: &ReceiptItem) -> Vec<String> {
    let mut lines = item.details.clone();
    if let Some(quote) = &item.quote {
        lines.push(match &item.source {
            Some(file) => format!("from {file}: \"{quote}\""),
            None => format!("your words: \"{quote}\""),
        });
    }
    lines
}

pub(crate) const LOOKED_FOR: &str = "Ren looked for lost or weaker tests, removed or doubled functions and classes, new dependencies and leftover files.";
pub(crate) const NOT_CHECKED: &str = "It did not check that the change does what you asked.";
pub(crate) const ACCOUNT: &str = "THE MODEL'S OWN ACCOUNT, NOT CHECKED";
const LISTED_UNREAD: usize = 3;

pub(crate) fn models(item: &ReceiptItem) -> bool {
    item.basis != Basis::Seen
}

pub(crate) fn unread(view: &DraftView) -> Option<String> {
    let files = &view.receipt.unread;
    if files.is_empty() {
        return None;
    }
    let mut named = files[..files.len().min(LISTED_UNREAD)].join(", ");
    if files.len() > LISTED_UNREAD {
        named.push_str(&format!(" and {} more", files.len() - LISTED_UNREAD));
    }
    Some(format!("Ren's checks did not read: {named}"))
}

pub(crate) fn account(view: &DraftView) -> String {
    match view
        .receipt
        .items
        .iter()
        .filter(|item| models(item))
        .count()
    {
        0 => "The model noted nothing".to_owned(),
        n => format!(
            "The model's own account: {}, not checked",
            counted(n, "note", "notes")
        ),
    }
}

fn counted(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

pub(crate) fn proofs(view: &DraftView) -> Vec<(&ProofView, Vec<String>)> {
    let mut ordered: Vec<&ProofView> = view.receipt.proofs.iter().collect();
    ordered.sort_by_key(|proof| (!tests(view, proof), !holds(view, proof), !proof.current));
    ordered
        .into_iter()
        .map(|proof| {
            let check = view.check.as_ref().filter(|c| c.command == proof.command);
            let ended = match proof.passed {
                true if partly(&proof.command) => None,
                true => Some("passed"),
                false => Some("failed"),
            };
            let mut lines = vec![match check {
                Some(check) => check.said.clone(),
                None => match ended {
                    Some(ended) => format!("the model ran, {ended}: {}", named(&proof.command)),
                    None => format!("the model ran: {}", named(&proof.command)),
                },
            }];
            if check.is_none() && ended.is_none() {
                lines.push("only its last part is known to have worked".to_owned());
            }
            if check.is_none() && ended == Some("passed") && proof.changed == 0 && serious(view) {
                lines.push("read the !! items first: this pass may not mean much".to_owned());
            }
            if proof.changed > 0 {
                let files = counted(proof.changed as usize, "file", "files");
                lines.push(format!(
                    "it changed {files} itself, so it proves nothing about them"
                ));
            } else if proof.current {
                lines.push(match view.files.len() {
                    1 => "on your project + this file".to_owned(),
                    n => format!("on your project + these {n} files"),
                });
            } else {
                lines.push("on an earlier draft, not the changes here".to_owned());
            }
            if proof.project_changed {
                lines.push("your project changed since".to_owned());
            }
            (proof, lines)
        })
        .collect()
}

fn serious(view: &DraftView) -> bool {
    view.receipt
        .items
        .iter()
        .any(|item| item.mark == Some(Mark::Serious))
}

pub(crate) fn tests(view: &DraftView, proof: &ProofView) -> bool {
    view.check
        .as_ref()
        .is_some_and(|check| check.command == proof.command)
}

pub(crate) fn holds(view: &DraftView, proof: &ProofView) -> bool {
    let uncounted = view.check.as_ref().is_some_and(|check| {
        check.command == proof.command && check.result == CheckResult::NotChecked
    });
    !uncounted
        && proof.passed
        && !partly(&proof.command)
        && proof.current
        && !proof.project_changed
        && !serious(view)
}

const HARMLESS: [&str; 16] = [
    "nproc", "date", "cat", "pwd", "git", "dirname", "basename", "which", "uname", "hostname",
    "id", "mktemp", "ls", "wc", "head", "realpath",
];
const TALKERS: [&str; 9] = [
    "echo", "printf", "export", "true", ":", "local", "declare", "readonly", "typeset",
];

fn substitution(open: char, rest: &str) -> (&str, usize) {
    if open == '`' {
        return match rest.find('`') {
            Some(end) => (&rest[..end], end + 1),
            None => (rest, rest.len()),
        };
    }
    let mut depth = 0;
    for (at, sign) in rest.char_indices() {
        match sign {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (&rest[1..at], at + 1);
        }
    }
    (&rest[1..], rest.len())
}

fn harmless(inner: &str) -> bool {
    inner.starts_with('(')
        || inner.split(['|', ';', '&', '\n']).all(|part| {
            let first = part.split_whitespace().next();
            first.is_none_or(|word| HARMLESS.contains(&word))
        })
}

fn talks(outer: &str) -> bool {
    outer
        .split_whitespace()
        .map(|word| word.trim_start_matches(['(', '{']))
        .find(|word| !word.is_empty() && !word.contains('=') && *word != "env")
        .is_some_and(|word| TALKERS.contains(&word))
}

fn scripted(given: &str) -> bool {
    let given = given.replace("\\\n", " ");
    let given = given.trim_end();
    let segment = given.rsplit(['&', '|', ';', '\n']).next().unwrap_or(given);
    let shell = segment.split_whitespace().any(|word| {
        matches!(
            word.rsplit('/').next(),
            Some("sh" | "bash" | "dash" | "zsh")
        )
    });
    let last = segment.split_whitespace().rev().find(|word| *word != "--");
    last.is_some_and(|word| {
        let flag = word.starts_with('-') && !word.starts_with("--") && word.contains('c');
        word == "eval" || shell && flag
    })
}

fn more(rest: &str) -> bool {
    rest.lines()
        .map(str::trim)
        .any(|line| !line.is_empty() && !line.starts_with('#'))
}

fn partly(command: &str) -> bool {
    let command = command.trim();
    let mut quote = None;
    let mut script: Option<String> = None;
    let (mut previous, mut before) = (' ', ' ');
    let mut outer = String::new();
    let mut unheard = false;
    let mut ran = false;
    let mut read = 0;
    while let Some(sign) = command[read..].chars().next() {
        read += sign.len_utf8();
        let opens = sign == '`' || sign == '$' && command[read..].starts_with('(');
        if opens && script.is_none() && quote != Some('\'') {
            let (inner, length) = substitution(sign, &command[read..]);
            read += length;
            if !harmless(inner) {
                if partly(inner) {
                    return true;
                }
                unheard = true;
            }
            (ran, previous, before) = (true, ')', ')');
            continue;
        }
        match quote {
            Some(open) if sign == open => {
                quote = None;
                if script.take().is_some_and(|inner| partly(&inner)) {
                    return true;
                }
            }
            Some(open) => {
                let mut held = Some(sign);
                if sign == '\\' && open == '"' {
                    held = command[read..].chars().next();
                    read += held.map_or(0, char::len_utf8);
                }
                if let (Some(inner), Some(held)) = (script.as_mut(), held) {
                    inner.push(held);
                }
            }
            None => match sign {
                '\\' => {
                    if command[read..].starts_with(';') && command.contains("-exec") {
                        return true;
                    }
                    read += command[read..].chars().next().map_or(0, char::len_utf8);
                }
                '\'' | '"' => {
                    script = scripted(&command[..read - 1]).then(String::new);
                    quote = Some(sign);
                }
                '#' if previous.is_whitespace() => {
                    read += command[read..].find('\n').unwrap_or(command.len() - read);
                    continue;
                }
                '!' if matches!(before, ' ' | '&' | '(' | '{') => return true,
                '|' | ';' => return true,
                '\n' if ran && before != '&' && more(&command[read..]) => return true,
                '&' if command[read..].starts_with('&') => {
                    read += 1;
                    if unheard && talks(&outer) {
                        return true;
                    }
                    outer.clear();
                    unheard = false;
                    (previous, before) = ('&', '&');
                    continue;
                }
                '&' if previous != '>' && !command[read..].starts_with('>') => return true,
                other => outer.push(other),
            },
        }
        ran |= quote.is_some() || !sign.is_whitespace() && sign != '#';
        if !sign.is_whitespace() {
            before = sign;
        }
        previous = sign;
    }
    unheard && talks(&outer)
}

fn named(command: &str) -> String {
    match command.split_once('\n') {
        Some((first, _)) => format!("{first} …"),
        None => command.to_owned(),
    }
}

pub(crate) fn older(view: &DraftView) -> Option<String> {
    let said = match view.receipt.older {
        0 => return None,
        1 => "1 earlier command ran on an older version of these changes".to_owned(),
        n => format!("{n} earlier commands ran on older versions of these changes"),
    };
    Some(said)
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..=89 => format!("{seconds} s"),
        90..=5399 => format!("{} min", (seconds + 30) / 60),
        _ => format!("{} h {} min", seconds / 3600, seconds % 3600 / 60),
    }
}

fn price(price: Option<u64>) -> String {
    match price {
        None => "price unknown".to_owned(),
        Some(0) => "no per-use price".to_owned(),
        Some(micro) if micro < 1000 => "under $0.001".to_owned(),
        Some(micro) => format!("about ${:.3}", micro as f64 / 1e6),
    }
}

pub(crate) fn cost(cost: &Cost) -> String {
    let amount = |n: u64| format!("{} tokens", grouped(n));
    let mut parts = Vec::new();
    if cost.reported > 0 || cost.estimated == 0 {
        parts.push(amount(cost.reported));
    }
    if cost.cached > 0 {
        parts.push(format!("({} cached)", amount(cost.cached)));
    }
    if cost.estimated > 0 && parts.is_empty() {
        parts.push(format!("{} estimated", amount(cost.estimated)));
    } else if cost.estimated > 0 {
        parts.push(format!("plus {} estimated", grouped(cost.estimated)));
    }
    let used = parts.join(" ");
    format!(
        "{} · {used} · {} · {}",
        counted(cost.calls as usize, "call", "calls"),
        duration(cost.seconds),
        price(cost.price)
    )
}

fn heading(title: &str, markdown: bool) -> String {
    match markdown {
        true => format!("\n## {title}\n"),
        false => format!("{}:\n", title.to_uppercase()),
    }
}

pub(crate) fn text(view: &DraftView, quotes: bool, markdown: bool) -> String {
    let mut text = String::new();
    if view.partial {
        text.push_str("This task stopped part way; its changes may be unfinished.\n");
    }
    if markdown {
        if quotes && let Some(task) = view.task.lines().next() {
            text.push_str(&format!("# {task}\n"));
        }
        text.push_str(&heading("Changed", markdown));
        for file in &view.files {
            text.push_str(&format!(
                "- `{}` +{} -{}\n",
                file.path, file.added, file.removed
            ));
        }
    }
    text.push_str(&heading("Ren's checks", markdown));
    let (model, seen): (Vec<&ReceiptItem>, Vec<&ReceiptItem>) =
        view.receipt.items.iter().partition(|item| models(item));
    for item in seen {
        text.push_str(&line(item, quotes, markdown));
    }
    text.push_str(&format!("- {LOOKED_FOR}\n- {NOT_CHECKED}\n"));
    if let Some(unread) = unread(view) {
        text.push_str(&format!("- {unread}\n"));
    }
    text.push_str(&heading("Tests and commands", markdown));
    let proofs = proofs(view);
    let unproved = view
        .check
        .as_ref()
        .filter(|check| check.result == CheckResult::NotChecked);
    if let Some(check) = unproved {
        let flag = if markdown { "**!**" } else { "!" };
        text.push_str(&format!("- {flag} {}\n", check.said));
        if !check.tests_changed.is_empty() {
            let files = check.tests_changed.join(", ");
            text.push_str(&format!(
                "  - read these, they change how it is tested: {files}\n"
            ));
        }
    } else if proofs.is_empty() {
        text.push_str("- nothing: no command or check ran\n");
    }
    for (proof, lines) in proofs {
        if unproved.is_none_or(|check| check.command != proof.command) {
            text.push_str(&format!("- {}\n", lines.join("; ")));
        }
    }
    if let Some(older) = older(view) {
        text.push_str(&format!("- {older}\n"));
    }
    text.push_str(&heading("Cost", markdown));
    text.push_str(&format!("{}\n", cost(&view.receipt.cost)));
    text.push_str(&heading("The model's own account, not checked", markdown));
    if model.is_empty() {
        text.push_str("- the model noted nothing\n");
    }
    for item in model {
        text.push_str(&line(item, quotes, markdown));
    }
    text
}

fn line(item: &ReceiptItem, quotes: bool, markdown: bool) -> String {
    let flag = match mark(item) {
        " " => String::new(),
        mark if markdown => format!("**{mark}** "),
        mark => format!("{mark} "),
    };
    let skipped = if item.skipped { "skipped: " } else { "" };
    let by = match (said_by(item.basis), markdown) {
        ("", _) => String::new(),
        (by, true) => format!(" _({by})_"),
        (by, false) => format!(" ({by})"),
    };
    let mut said = format!("- {flag}{skipped}{}{by}\n", item.text);
    let shown = if quotes {
        details(item)
    } else {
        item.details.clone()
    };
    for detail in shown {
        said.push_str(&format!("  - {detail}\n"));
    }
    said
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_task_is_not_rounded_to_whole_hours() {
        assert_eq!(duration(5_399), "90 min");
        assert_eq!(duration(5_410), "1 h 30 min");
        assert_eq!(duration(9_000), "2 h 30 min");
    }

    #[test]
    fn reported_and_estimated_tokens_read_as_two_parts_of_one_sum() {
        let spent = Cost {
            calls: 2,
            reported: 45_000,
            cached: 0,
            estimated: 6_000,
            seconds: 5,
            price: None,
        };
        let said = cost(&spent);
        assert!(said.contains("45k tokens plus 6k estimated"), "{said}");
    }
}
