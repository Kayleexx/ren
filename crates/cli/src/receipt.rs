use crate::tui::grouped;
use protocol::{Basis, CheckResult, Cost, DraftView, Mark, ProofView, ReceiptItem};

pub(crate) fn said_by(basis: Basis) -> &'static str {
    match basis {
        Basis::You => "you asked",
        Basis::Rule => "your rule",
        Basis::Agent => "agent says",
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

fn counted(n: usize, one: &str, many: &str) -> String {
    match n {
        1 => format!("1 {one}"),
        n => format!("{n} {many}"),
    }
}

/// Proofs, the ones about the changes under review first.
pub(crate) fn proofs(view: &DraftView) -> Vec<(&ProofView, Vec<String>)> {
    let mut ordered: Vec<&ProofView> = view.receipt.proofs.iter().collect();
    ordered.sort_by_key(|proof| (!proved(view, proof), !proof.current));
    ordered
        .into_iter()
        .map(|proof| {
            let check = view.check.as_ref().filter(|c| c.command == proof.command);
            let ended = if proof.passed { "passed" } else { "failed" };
            let mut lines = vec![match check {
                Some(check) => check.said.clone(),
                None => format!("{} {ended}", named(&proof.command)),
            }];
            if check.is_none() && proof.passed && proof.changed == 0 && serious(view) {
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

pub(crate) fn proved(view: &DraftView, proof: &ProofView) -> bool {
    proof.passed && proof.current && !proof.project_changed && !serious(view)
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
        _ => format!("{} h", (seconds + 1800) / 3600),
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
    if cost.estimated > 0 {
        parts.push(format!("{} estimated", amount(cost.estimated)));
    }
    let used = parts.join(" ");
    format!(
        "{} · {used} · {} · {}",
        counted(cost.calls as usize, "call", "calls"),
        duration(cost.seconds),
        price(cost.price)
    )
}

pub(crate) const NOTHING_NOTED: &str = "the agent noted no choices";

fn heading(title: &str, markdown: bool) -> String {
    match markdown {
        true => format!("\n## {title}\n"),
        false => format!("{}:\n", title.to_uppercase()),
    }
}

/// The sections as text or Markdown. Your own words are left out unless asked for.
pub(crate) fn text(view: &DraftView, quotes: bool, markdown: bool) -> String {
    let mut text = String::new();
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
    for (title, skipped) in [("Decisions", false), ("Skipped", true)] {
        let items: Vec<&ReceiptItem> = view
            .receipt
            .items
            .iter()
            .filter(|item| item.skipped == skipped)
            .collect();
        if items.is_empty() {
            continue;
        }
        text.push_str(&heading(title, markdown));
        for item in items {
            let flag = match mark(item) {
                " " => String::new(),
                mark if markdown => format!("**{mark}** "),
                mark => format!("{mark} "),
            };
            let by = said_by(item.basis);
            text.push_str(&match markdown {
                true => format!("- {flag}{} _({by})_\n", item.text),
                false => format!("- {flag}{} ({by})\n", item.text),
            });
            let shown = if quotes {
                details(item)
            } else {
                item.details.clone()
            };
            for line in shown {
                text.push_str(&format!("  - {line}\n"));
            }
        }
    }
    if !view.receipt.noted {
        text.push_str(&format!("{NOTHING_NOTED}\n"));
    }
    text.push_str(&heading("Proved", markdown));
    let proofs = proofs(view);
    let unproved = view.check.as_ref().filter(|check| {
        check.result == CheckResult::NotChecked
            && !proofs
                .iter()
                .any(|(proof, _)| proof.command == check.command)
    });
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
    for (_, lines) in proofs {
        text.push_str(&format!("- {}\n", lines.join("; ")));
    }
    if let Some(older) = older(view) {
        text.push_str(&format!("- {older}\n"));
    }
    text.push_str(&heading("Cost", markdown));
    text.push_str(&format!("{}\n", cost(&view.receipt.cost)));
    text
}
