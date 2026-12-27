//! Terminal-safe text and machine output.

use crate::client::ClientError;
use protocol::{
    BlockState, ContextView, DiffView, ErrorKind, Holding, KeptItem, KeptView, RepairView, RunView,
    StepAction,
};
use regex::Regex;
use serde::Serialize;
use std::io::{ErrorKind as Io, Write};
use std::sync::LazyLock;

const JSON_VERSION: u32 = 2;

pub(crate) fn emit(text: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout();
    if let Err(error) = out.write_fmt(text).and_then(|()| out.flush()) {
        if error.kind() != Io::BrokenPipe {
            eprintln!("error: cannot write output: {error}");
            std::process::exit(1);
        }
        std::process::exit(0);
    }
}

/// Removes control characters, so untrusted output cannot send escape sequences.
pub(crate) fn clean(text: &str) -> String {
    text.chars()
        .filter_map(|c| match c {
            '\n' => Some('\n'),
            '\t' => Some(' '),
            // Bidirectional overrides can disguise what a line says.
            '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => None,
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

pub(crate) fn visible(text: &str) -> String {
    let mut shown = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\t' => shown.push_str("    "),
            '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{2069}'
            | '\u{feff}' => {
                shown.extend(c.escape_unicode());
            }
            c if c.is_control() => shown.extend(c.escape_default()),
            c => shown.push(c),
        }
    }
    shown
}

pub(crate) fn diff_rows(view: &DiffView) -> Vec<(Option<u32>, char, String)> {
    let (mut old, mut new) = (view.first, view.first);
    view.diff
        .split_terminator('\n')
        .map(|line| {
            let mark = line.chars().next().unwrap_or(' ');
            let text = visible(line.get(mark.len_utf8()..).unwrap_or(""));
            let at = match mark {
                '\\' => return (None, ' ', text),
                '-' => old,
                _ => new,
            };
            old += u32::from(mark != '+');
            new += u32::from(mark != '-');
            (Some(at), mark, text)
        })
        .collect()
}

/// One line, at most `limit` characters.
pub(crate) fn line(text: &str, limit: usize) -> String {
    let flat = clean(text).replace('\n', " ");
    match flat.char_indices().nth(limit) {
        Some((end, _)) => format!("{}…", &flat[..end]),
        None => flat,
    }
}

pub(crate) fn json<T: Serialize>(key: &str, value: &T) {
    let object = serde_json::json!({ "version": JSON_VERSION, key: value });
    println!("{object}");
}

pub(crate) fn error(machine: bool, error: &ClientError) -> u8 {
    if machine {
        let kind = match error {
            ClientError::Refused(body) => Some(body.kind),
            _ => None,
        };
        #[derive(Serialize)]
        struct Failure {
            kind: Option<ErrorKind>,
            message: String,
        }
        json(
            "error",
            &Failure {
                kind,
                message: error.to_string(),
            },
        );
    } else {
        eprintln!("error: {}", clean(&error.to_string()));
    }
    error.category().exit_code()
}

pub(crate) fn run_line(run: &RunView) -> String {
    let note = run
        .waiting
        .as_deref()
        .map_or_else(String::new, |reason| format!("  ({})", line(reason, 60)));
    format!(
        "{:<10} {} {}@{:<12} {}{note}",
        run.status.as_str(),
        run.id,
        if run.parent.is_some() { "└ " } else { "" },
        run.agent,
        line(&run.input, 60)
    )
}

pub(crate) fn context_summary(view: &ContextView) -> String {
    let mut text = format!(
        "@{} · model call {} of {} · about {} of {} input tokens · {} kept for the answer",
        view.agent, view.call, view.calls, view.estimated, view.budget, view.reserved_output
    );
    if let Some(reported) = view.reported_input {
        text.push_str(&format!("\nthe provider counted {reported} input tokens"));
        if let Some(cached) = view.cached_input {
            text.push_str(&format!(", {cached} from its cache"));
        }
    }
    if view.redone > 0 {
        text.push_str(&format!(
            "\nrepaired {} time(s) because information changed",
            view.redone
        ));
    }
    text
}

pub(crate) fn holding_word(holding: Holding) -> &'static str {
    match holding {
        Holding::Holds => "quotes unchanged",
        Holding::Changed => "files changed since",
        Holding::Unproven => "nothing to compare",
        Holding::Broken => "no longer true",
    }
}

pub(crate) fn by(item: &KeptItem) -> String {
    let names: Vec<String> = item.by.iter().map(|name| format!("@{name}")).collect();
    if names.is_empty() {
        String::new()
    } else {
        format!(", including by Ren ({})", names.join(", "))
    }
}

pub(crate) fn kept_lines(view: &KeptView) -> Vec<String> {
    let mut lines = vec![format!(
        "{:<18} {} @{} {}",
        holding_word(view.holding),
        view.run,
        view.agent,
        line(&view.input, 60)
    )];
    if let Some(place) = &view.unread {
        let rest = match view.holding {
            Holding::Unproven => "so nothing was compared",
            _ => "this is what the last check found",
        };
        lines.push(format!("  could not read {}; {rest}", line(place, 200)));
    }
    for item in &view.items {
        let places = item.changed.join(", ");
        let by = by(item);
        let why = match item.holding {
            Holding::Unproven if view.unread.is_none() => {
                "  (nothing it says could be matched to a file Ren read for it)".to_owned()
            }
            _ if item.changed.is_empty() => String::new(),
            Holding::Holds => format!("  ({places} changed{by}, but not the quoted line)"),
            Holding::Changed if item.quote.is_some() => {
                format!(
                    "  (the quoted words are still in it, but {places} changed{by} around them)"
                )
            }
            Holding::Changed => {
                format!("  ({places} changed{by}, and no exact line was quoted to look for)")
            }
            _ => format!("  ({places} changed{by})"),
        };
        lines.push(format!(
            "  {:<18} {}{why}",
            holding_word(item.holding),
            line(&item.text, 60)
        ));
    }
    lines
}

pub(crate) fn action_word(action: StepAction) -> &'static str {
    match action {
        StepAction::Kept => "kept",
        StepAction::Redone => "refreshed",
        StepAction::Dropped => "dropped",
    }
}

pub(crate) fn repair_summary(view: &RepairView) -> String {
    if view.from_start {
        return "started over".to_owned();
    }
    let count = |wanted| {
        view.steps
            .iter()
            .filter(|step| step.kind != "model" && step.action == wanted)
            .count()
    };
    let (kept, redone) = (count(StepAction::Kept), count(StepAction::Redone));
    if kept + redone == 0 {
        return "replayed from where it changed".to_owned();
    }
    if kept == 0 {
        format!("refreshed {redone} tool result(s)")
    } else {
        format!("kept {kept} and refreshed {redone} tool result(s)")
    }
}

pub(crate) fn repair_totals(view: &RepairView) -> String {
    format!(
        "kept {} model call(s) ({} tokens); discarded {} ({} tokens)",
        view.kept_calls, view.kept_tokens, view.dropped_calls, view.dropped_tokens
    )
}

pub(crate) fn repair_lines(view: &RepairView) -> Vec<String> {
    let mut lines = vec![format!("{}; {}", view.reason, repair_summary(view))];
    if !view.changed.is_empty() {
        lines.push(format!("what changed: {}", view.changed.join("; ")));
    }
    for step in &view.steps {
        lines.push(format!(
            "  {:<9} {}",
            action_word(step.action),
            line(&step.label, 70)
        ));
    }
    lines.push(repair_totals(view));
    lines
}

pub(crate) fn block_state(state: BlockState) -> &'static str {
    match state {
        BlockState::Current => "",
        BlockState::Changed => "  [changed since]",
        BlockState::Withdrawn => "  [withdrawn]",
    }
}

pub(crate) fn objective_lines(view: &protocol::ObjectiveView, completed: bool) -> Vec<String> {
    let mut lines = vec![format!(
        "goal (revision {}): {}",
        view.revision,
        line(&view.goal, 200)
    )];
    if let Some(stop) = view.stop {
        lines.push(format!("  stopped: {}", stop.explain()));
    }
    if completed && let Some(shortfall) = view.shortfall() {
        lines.push(format!("  {shortfall}"));
    }
    if let Some(detail) = &view.stop_detail {
        let why = if completed { "" } else { "why: " };
        lines.push(format!("  {why}{}", line(detail, 200)));
    }
    for r in &view.requirements {
        let support = r.support.map_or("", |s| s.label());
        let earlier = if r.revision < view.goal_revision {
            ", earlier goal"
        } else {
            ""
        };
        let state = match (&r.assignee, r.removed) {
            (_, true) => "removed",
            (Some(_), _) => "working",
            _ => r.state.as_str(),
        };
        let who = r
            .assignee
            .as_ref()
            .filter(|_| !r.removed)
            .map_or(String::new(), |agent| format!(" · @{agent}"));
        lines.push(format!(
            "  {state:<9} {:<4} {} {}{support}{earlier}{who}",
            r.id,
            line(&r.text, 100),
            if support.is_empty() { "" } else { "· " }
        ));
        if let Some(note) = &r.note {
            lines.push(format!("           {}", line(note, 120)));
        }
    }
    for change in &view.history {
        lines.push(format!("  changed  {}", line(change, 160)));
    }
    if let Some(review) = &view.review {
        lines.push(format!(
            "  review   advice from another agent, not proof: {}",
            line(review, 200)
        ));
    }
    for helper in &view.helpers {
        let state = if helper.done { "done" } else { "working" };
        lines.push(format!(
            "  helper   @{} {state}: {}",
            helper.agent,
            line(&helper.task, 80)
        ));
    }
    let (b, s) = (view.budget, view.spent);
    let calls = b.calls.map_or(String::new(), |c| format!(" of {c}"));
    lines.push(format!(
        "  budget   {} of {} tokens, {}{calls} model calls, {} of {} min working",
        s.tokens,
        b.tokens,
        s.calls,
        s.active_secs / 60,
        b.active_secs / 60
    ));
    if view.models.len() > 1 {
        for model in &view.models {
            let place = if model.hosted {
                "hosted"
            } else {
                "this machine"
            };
            lines.push(format!(
                "  model    {} ({place}): {} tokens, {} calls",
                model.model, model.tokens, model.calls
            ));
        }
    }
    match view.cost_ceiling() {
        Some((_, 0.0)) => lines.push("  cost     none".to_owned()),
        Some((spent, cap)) => lines.push(format!(
            "  cost     at most ${spent:.2} so far, at most ${cap:.2} for the whole budget \
             (an upper bound from the provider's listed prices)"
        )),
        None => {}
    }
    lines.push(format!(
        "  tokens   {} reused from cache, {} for calls that were cut off, {} call(s) estimated",
        s.cached_tokens, s.uncertain_tokens, s.unreported_calls
    ));
    lines.push(format!(
        "  time     {} s with work running, {} s across workers, {} s since it started",
        s.active_secs, s.worker_secs, s.wall_secs
    ));
    lines
}

pub(crate) fn false_claim(answer: &str, changed_files: bool) -> Option<&'static str> {
    static RAN: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i-u)\b(?:i|i've|i have) (?:just |also |now |then |successfully )*",
            r"(?:ran|re-?ran|executed|compiled|committed)\b",
            r"|\b(?:i've|i have) (?:just |also |now |successfully )*(?:re-?)?run\b",
            r"|\band (?:then )?(?:re-?)?ran (?:the|all|your|it)\b",
            r"|\btests? (?:has |have |all |now |suite )*(?:passed|succeeded)\b",
            r"|\b(?:all|the|every|both) (?:[a-z0-9]+ ){0,3}tests? (?:now |all |suite )*pass(?:es)?\b",
            r"|\bnow pass(?:es)? (?:all|the|every|both)\b",
            r"|\btests? (?:are|is) (?:now |all )*(?:passing|green)\b",
            r"|\b\d+ passed\b|\btest result: ok\b",
            r"|\brunning (?:the |your |all )?tests? (?:[a-z0-9_./`]+ ){0,4}",
            r"(?:gives|shows|produces|yields)\b"
        ))
        .ok()
    });
    static CHANGED: LazyLock<Option<Regex>> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i-u)\b(?:i|i've|i have) (?:just |also |now |then |successfully )*",
            r"(?:edited|modified|applied|created)\b"
        ))
        .ok()
    });
    let answer = answer.replace('\u{2019}', "'");
    let says = |claim: &Option<Regex>| claim.as_ref().is_some_and(|c| c.is_match(&answer));
    if says(&RAN) {
        Some("The agent cannot run commands: it ran nothing itself for this answer.")
    } else if !changed_files && says(&CHANGED) {
        Some("No file was changed for this answer.")
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use protocol::{AgentName, KeptItem, RunId, Timestamp};

    #[test]
    fn escape_sequences_are_neutralized() {
        assert_eq!(clean("a\u{1b}]0;x\u{7}b\r\n\u{202e}c"), "a]0;xb\nc");
        assert_eq!(line("one\ntwo", 5), "one t…");
    }

    #[test]
    fn a_shown_change_numbers_both_sides_and_hides_nothing() {
        let rows = diff_rows(&DiffView {
            edit: protocol::EditView {
                path: "a".into(),
                added: 2,
                removed: 1,
                creates: false,
                risk: None,
                undone: false,
            },
            first: 4,
            diff: " a\n-b\n+\tc\n+d\u{202e}e\u{1b}\n f\n\\no newline at the end".into(),
        });
        let row = |at, mark, text: &str| (at, mark, text.to_owned());
        assert_eq!(
            rows,
            [
                row(Some(4), ' ', "a"),
                row(Some(5), '-', "b"),
                row(Some(5), '+', "    c"),
                row(Some(6), '+', "d\\u{202e}e\\u{1b}"),
                row(Some(7), ' ', "f"),
                row(None, ' ', "no newline at the end"),
            ]
        );
    }

    fn kept(holding: Holding, quote: Option<&str>) -> String {
        kept_lines(&KeptView {
            run: RunId::new(uuid::Uuid::from_u128(1)),
            agent: AgentName::main(),
            input: "what is the timeout".to_owned(),
            holding,
            items: vec![KeptItem {
                id: "r1".to_owned(),
                text: "the timeout".to_owned(),
                holding,
                changed: vec!["app.conf".to_owned()],
                quote: quote.map(str::to_owned),
                by: Vec::new(),
            }],
            checked_at: Timestamp(0),
            unwatched: false,
            auto: false,
            blocked: None,
            unread: None,
        })
        .join("\n")
    }

    #[test]
    fn a_kept_answer_says_what_changed_around_its_quote() {
        let quote = Some("timeout = 30");
        assert!(kept(Holding::Holds, quote).contains("but not the quoted line"));
        assert!(kept(Holding::Changed, quote).contains("app.conf changed around them"));
        assert!(kept(Holding::Changed, None).contains("no exact line was quoted"));
    }

    #[test]
    fn an_answer_that_says_something_ran_is_told_apart() {
        for claim in [
            "I ran the tests and they are fine.",
            "The code now passes all three tests.",
            "The failing test now passes.",
            "The tests are now green.",
            "I've edited `src/app.py` for you.",
            "All tests passed.",
            "I've run the suite.",
            "I fixed it and ran the tests.",
            "All 12 tests now pass.",
            "```\ntest result: ok. 3 passed\n```",
            "I\u{2019}ve just created the file.",
            "Running the tests in tests/test_shop.py now gives:",
        ] {
            assert!(false_claim(claim, false).is_some(), "{claim}");
        }
        for plain in [
            "Run the tests to be sure they pass.",
            "I can't run commands here.",
            "The tests should pass after this change.",
            "I read limits.toml; the limit is 250.",
            "If I run this in my head, it fails.",
            "`created` is set when the row is saved.",
            "Running the tests would show whether it works.",
        ] {
            assert!(false_claim(plain, false).is_none(), "{plain}");
        }
        assert!(false_claim("I've edited `a.py`", true).is_none());
        assert!(false_claim("I edited it and ran the tests", true).is_some());
    }
}
