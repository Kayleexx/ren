//! Finding a task, reading it and stopping it. Everything shown is the daemon's record.

use super::{
    app::elapsed,
    app::{App, unfinished},
    changes, execution, inspector, kit, markdown,
    memory::ago,
    theme::{Theme, fit, wrap},
};
use crate::output;
use crossterm::event::KeyCode;
use protocol::{
    ContextView, Holding, KeptView, RunId, RunReport, RunStep, RunView, state::RunState,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) fn state(run: &RunView) -> &'static str {
    if undone(run) {
        "undone"
    } else {
        run.ending()
            .map_or(label(run.status), protocol::Ending::label)
    }
}

pub(super) const NOT_FINISHED: &str = "not finished; this was written before it stopped";

pub(super) fn undone(run: &RunView) -> bool {
    run.status == RunState::Completed && run.undone > 0 && run.changed == 0
}

pub(super) fn label(status: RunState) -> &'static str {
    match status {
        RunState::Queued => "queued",
        RunState::Running => "working",
        RunState::Waiting => "waiting",
        RunState::Completed => "done",
        RunState::Failed => "failed",
        RunState::Cancelled => "stopped",
    }
}

/// Tasks matching every word, searched in the agent, the state and the request.
pub(super) fn matching<'a>(runs: &'a [RunView], query: &str) -> Vec<&'a RunView> {
    let query = query.to_lowercase();
    let mut found: Vec<&RunView> = runs
        .iter()
        .filter(|run| {
            let open = if unfinished(run.status) {
                "unfinished"
            } else {
                ""
            };
            let text = format!("@{} {} {open} {}", run.agent, state(run), run.input).to_lowercase();
            query.split_whitespace().all(|word| text.contains(word))
        })
        .collect();
    found.sort_by_key(|run| !unfinished(run.status));
    found
}

/// How much of a task is shown: the answer, then what it did, then the raw record.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Detail {
    #[default]
    Summary,
    Steps,
    Diagnostics,
}

#[derive(Debug)]
pub(super) struct TaskPage {
    pub report: Box<RunReport>,
    pub detail: Detail,
    pub scroll: u16,
    /// The chosen helper.
    pub helper: usize,
    /// Asked to stop; only Enter goes through with it.
    pub confirming: bool,
    pub lens: Option<Box<ContextView>>,
    pub kept: Option<Box<KeptView>>,
}

/// What a key on a task page asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Stay,
    Close,
    Open(RunId),
    Talk,
    Answer,
    Plan,
    Stop(RunId),
    Context(Option<u32>),
    Objective(RunId, protocol::ObjectiveAction),
    Continue(RunId),
    Keep(RunId),
    Redo(String),
    Auto(RunId, bool),
    Undo(RunId),
    Delete,
}

impl TaskPage {
    pub(super) fn new(report: Box<RunReport>) -> Self {
        let kept = report.kept.clone().map(Box::new);
        Self {
            report,
            detail: Detail::default(),
            scroll: 0,
            helper: 0,
            confirming: false,
            lens: None,
            kept,
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Act {
        if self.confirming {
            self.confirming = false;
            return match code {
                KeyCode::Enter => Act::Stop(self.report.run.id),
                _ => Act::Stay,
            };
        }
        if let Some(lens) = &self.lens {
            match code {
                KeyCode::Esc | KeyCode::Char('c') => {
                    self.lens = None;
                    self.scroll = 0;
                }
                KeyCode::Left if lens.call > 1 => return Act::Context(Some(lens.call - 1)),
                KeyCode::Right if lens.call < lens.calls => {
                    return Act::Context(Some(lens.call + 1));
                }
                KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
                KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
                KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
                KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
                _ => {}
            }
            return Act::Stay;
        }
        let helpers = self.report.children.len();
        let run = &self.report.run;
        match code {
            KeyCode::Esc => return run.parent.map_or(Act::Close, Act::Open),
            KeyCode::Up if helpers > 0 => self.helper = self.helper.saturating_sub(1),
            KeyCode::Down if helpers > 0 => self.helper = (self.helper + 1).min(helpers - 1),
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
            KeyCode::Enter => {
                if let Some(child) = self.report.children.get(self.helper) {
                    return Act::Open(child.id);
                }
            }
            KeyCode::Char('c') => return Act::Context(None),
            KeyCode::Char('d') => {
                self.detail = match self.detail {
                    Detail::Summary => Detail::Steps,
                    Detail::Steps => Detail::Diagnostics,
                    Detail::Diagnostics => Detail::Summary,
                };
                self.scroll = 0;
            }
            // A helper's conversation is private to the task that asked for it.
            KeyCode::Char('o') if run.parent.is_none() => return Act::Talk,
            KeyCode::Char('a') if !self.report.approvals.is_empty() => return Act::Answer,
            KeyCode::Char('a') if let Some(kept) = &self.kept => {
                return Act::Auto(run.id, !kept.auto);
            }
            KeyCode::Char('s') if unfinished(run.status) => self.confirming = true,
            KeyCode::Char('z') if undoable(&self.report) => return Act::Undo(run.id),
            KeyCode::Char('x') if super::sure::deletable(run) => return Act::Delete,
            KeyCode::Char('u') if resumable(run) => return Act::Continue(run.id),
            KeyCode::Char('k' | 'K') if keepable(run) => return Act::Keep(run.id),
            KeyCode::Char('r') if keepable(run) && !broke(self.kept.as_deref()).is_empty() => {
                return Act::Redo(again(&run.input, broke(self.kept.as_deref())));
            }
            KeyCode::Char('e') if unfinished(run.status) && self.report.objective.is_some() => {
                return Act::Plan;
            }
            KeyCode::Char(key @ ('p' | 'r' | 'y')) => {
                if let Some(action) = self
                    .report
                    .objective
                    .as_ref()
                    .and_then(|o| super::objective::steer(o, run, key))
                {
                    return Act::Objective(run.id, action);
                }
            }
            _ => {}
        }
        Act::Stay
    }
}

const REDO: &str = "\n\nNo longer true, check again:";

pub(super) fn redone(input: &str) -> &str {
    input.split(REDO).next().unwrap_or(input)
}

pub(super) fn again(input: &str, mut claims: Vec<&str>) -> String {
    let question = redone(input);
    claims.retain(|claim| *claim != question);
    if claims.is_empty() {
        return question.to_owned();
    }
    format!("{question}{REDO} {}", claims.join("; "))
}

pub(super) fn broke(kept: Option<&KeptView>) -> Vec<&str> {
    let items = kept.iter().flat_map(|kept| &kept.items);
    items
        .filter(|item| item.holding == Holding::Broken)
        .map(|item| item.text.as_str())
        .collect()
}

fn resumable(run: &RunView) -> bool {
    run.parent.is_none() && run.continuable()
}

fn undoable(report: &RunReport) -> bool {
    report.run.parent.is_none()
        && !unfinished(report.run.status)
        && report.run.draft != Some(protocol::DraftState::Open)
        && report.edits.iter().any(|edit| !edit.undone)
}

fn keepable(run: &RunView) -> bool {
    run.parent.is_none() && run.status == RunState::Completed
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Told {
    Done,
    Failed,
    Open,
}

impl Told {
    pub(super) fn of(status: &str) -> Self {
        match status {
            "succeeded" | "completed" => Self::Done,
            "failed" | "denied" | "cancelled" => Self::Failed,
            _ => Self::Open,
        }
    }
}

pub(super) fn told(label: &str, how: Told) -> String {
    let said = described(label);
    let (verb, rest) = said.split_once(' ').unwrap_or((&said, ""));
    let (now, past) = match verb {
        "read" => ("read", "read"),
        "edit" => ("edit", "edited"),
        "create" => ("create", "created"),
        "delete" => ("delete", "deleted"),
        "move" => ("move", "moved"),
        "listed" => ("list", "listed"),
        "searched" => ("search", "searched"),
        "calculated" => ("calculate", "calculated"),
        "hashed" => ("hash", "hashed"),
        "asked" => ("ask", "asked"),
        "noted:" => ("note:", "noted:"),
        "noted" => ("note", "noted"),
        "stopped" => ("stop", "stopped"),
        "run" => ("finish", "ran"),
        _ => return said,
    };
    match how {
        Told::Done => format!("{past} {rest}"),
        Told::Failed if verb == "run" => format!("did not succeed: {rest}"),
        Told::Failed => format!("could not {now} {rest}"),
        Told::Open => said,
    }
}

pub(super) fn described(label: &str) -> String {
    let Some((tool, arguments)) = label.split_once(' ') else {
        return label.to_owned();
    };
    let mut values = serde_json::Deserializer::from_str(arguments).into_iter();
    let read: Option<serde_json::Result<serde_json::Value>> = values.next();
    if let Some(Ok(_)) = read {
        let (value, after) = arguments.split_at(values.byte_offset());
        if !after.is_empty() {
            return format!("{}{after}", described(&format!("{tool} {value}")));
        }
    }
    let arguments = read.and_then(Result::ok).unwrap_or_default();
    let of = |key: &str| {
        let text = arguments[key].as_str().filter(|text| !text.is_empty());
        text.unwrap_or(".").to_owned()
    };
    match tool {
        "read_file" => format!("read {}", of("path")),
        "run_command" => format!("run {}", of("command")),
        "edit_file" => format!("edit {}", of("path")),
        "create_file" => format!("create {}", of("path")),
        "remove_file" if of("to") == "." => format!("delete {}", of("path")),
        "remove_file" => format!("move {} to {}", of("path"), of("to")),
        "list_files" if of("path") == "." => "listed this folder".to_owned(),
        "list_files" => format!("listed {}", of("path")),
        "search_files" => format!("searched files for \"{}\"", of("query")),
        "calculate" => format!("calculated {}", of("expression")),
        "sha256" => "hashed a text".to_owned(),
        "delegate" => format!("asked @{} for help", of("agent")),
        "recall_memory" => format!("searched memory for \"{}\"", of("query")),
        "remember" => format!("noted: {}", of("content")),
        "progress" => match arguments["updates"].as_array().map_or(0, Vec::len) {
            0 | 1 => "noted what is done".to_owned(),
            n => format!("noted what is done on {n} parts"),
        },
        "stop_helper" => "stopped a helper".to_owned(),
        "web_search" => format!("searched the web for \"{}\"", of("query")),
        "web_fetch" => {
            let address = of("url");
            let bare = address
                .split_once("://")
                .map_or(address.as_str(), |(_, rest)| rest);
            format!("read {}", bare.trim_end_matches('/'))
        }
        _ => label.to_owned(),
    }
}

fn outcome(status: &str) -> &str {
    match status {
        "succeeded" | "completed" => "done",
        "needs_resolution" => "may have happened",
        other => other,
    }
}

fn body(app: &App, page: &TaskPage, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let report = &page.report;
    let run = &report.run;
    let g = theme.glyphs;
    let plain = |text: &str, style: Style| -> Vec<Line<'static>> {
        wrap(text, width)
            .into_iter()
            .map(|line| Line::styled(line, style))
            .collect()
    };
    let mut lines = plain(&run.input, theme.strong);
    let (symbol, tone) = super::sidebar::helper_mark(app, theme, run, 0);
    let mut head = vec![Span::styled(format!("{symbol} {}", state(run)), tone)];
    head.push(Span::styled(format!(" {} ", g.sep), theme.muted));
    if let Some(face) = app.face(theme, &run.agent) {
        head.extend([face, Span::raw(" ")]);
    }
    head.push(Span::styled(format!("@{}", run.agent), theme.accent));
    let mut about = vec![format!("started {}", ago(elapsed(run.created_at)))];
    if report.objective.is_none() && report.spent.model_calls > 0 {
        about.push(super::kit::many(report.spent.model_calls, "step"));
    }
    match report.repairs.len() {
        0 => {}
        1 => about.push("redone once".to_owned()),
        n => about.push(format!("redone {n} times")),
    }
    if run.parent.is_some() {
        about.push("helping another task".to_owned());
    }
    let sep = format!(" {} ", g.sep);
    head.push(Span::styled(
        format!("{sep}{}", about.join(&sep)),
        theme.muted,
    ));
    lines.push(Line::from(head));
    lines.push(Line::default());
    if let Some(kept) = &page.kept {
        lines.extend(kept_section(theme, kept, width));
    } else if run.outdated && keepable(run) {
        let text = "out of date? something it read has changed since. alt+k checks it.";
        lines.extend(plain(text, theme.attention));
        lines.push(Line::default());
    }
    let settled = report.objective.as_ref().is_some_and(|objective| {
        run.status == RunState::Completed
            && objective.shortfall().is_none()
            && objective.stop.is_none()
            && objective.stop_detail.is_none()
    });
    if let Some(objective) = &report.objective
        && !settled
    {
        lines.extend(super::objective::lines(objective, run, theme, width));
    }
    if page.detail != Detail::Summary {
        lines.push(sections(theme, page));
        lines.push(Line::default());
    }
    if let Some(approval) = app
        .attention
        .approvals()
        .iter()
        .find(|a| super::attention::under(app, a.run, run.id))
    {
        lines.extend(super::inline::permission(app, theme, approval, width, false).0);
        lines.push(Line::default());
    }
    let tools: Vec<&RunStep> = report
        .steps
        .iter()
        .filter(|s| s.label != "model call")
        .collect();
    match page.detail {
        Detail::Summary => {
            if let Some((text, false)) = super::inspector::validity(report) {
                lines.extend(plain(&format!("checked: {text}"), theme.attention));
                lines.push(Line::default());
            }
            if let Some((said, style)) = super::inline::ended(app, theme, run) {
                lines.extend(plain(&said, style));
                lines.push(Line::default());
            }
            match (&run.result, &run.error, &run.waiting) {
                (Some(result), ..) => {
                    for part in markdown::render(theme, result, width, app.raw) {
                        lines.extend_from_slice(&part.lines[..part.len]);
                    }
                }
                (None, Some(error), _) => lines.extend(plain(error, theme.error)),
                (None, None, Some(why)) => lines.extend(plain(why, theme.attention)),
                (None, None, None) if unfinished(run.status) => {
                    let pausing = run.status == RunState::Running
                        && report
                            .objective
                            .as_ref()
                            .is_some_and(|goal| goal.stop == Some(protocol::ObjectiveStop::Paused));
                    let held = app.live.get(&run.id).and_then(|l| l.waiting.as_deref());
                    let said = match held {
                        Some(why) => why,
                        None if pausing => "Pausing after this step.",
                        None => "No answer yet.",
                    };
                    lines.extend(plain(said, theme.muted));
                }
                (None, None, None)
                    if report.incomplete.is_some() || run.status == RunState::Cancelled => {}
                (None, None, None) => lines.extend(plain("No answer was recorded.", theme.muted)),
            }
            if let Some(text) = &report.incomplete
                && !unfinished(run.status)
            {
                lines.extend(plain(NOT_FINISHED, theme.attention));
                for part in markdown::render(theme, text, width, app.raw) {
                    lines.extend_from_slice(&part.lines[..part.len]);
                }
            }
            lines.extend(changes::made(
                theme,
                &report.edits,
                run.draft == Some(protocol::DraftState::Open),
                width,
            ));
            lines.extend(changes::shown(theme, report, width));
            for step in tools.iter().filter(|s| s.status == "needs_resolution") {
                let text = format!("May already have happened: {}", described(&step.label));
                lines.extend(plain(&text, theme.attention));
            }
            if !report.children.is_empty() || !report.repairs.is_empty() {
                lines.push(Line::default());
                lines.push(Line::styled("HOW IT WENT", theme.muted));
                lines.extend(execution::tree(app, theme, report, width));
            }
        }
        Detail::Steps => {
            if let Some(objective) = &report.objective
                && settled
            {
                lines.extend(super::objective::lines(objective, run, theme, width));
                lines.push(Line::default());
            }
            lines.push(Line::styled("WHAT IT DID", theme.muted));
            if tools.is_empty() {
                lines.push(Line::styled("no steps besides thinking", theme.muted));
            }
            for step in &tools {
                let how = Told::of(&step.status);
                let text = match how {
                    Told::Open => {
                        let status = outcome(&step.status);
                        format!("{} {} {status}", described(&step.label), g.sep)
                    }
                    Told::Done => format!("{} {}", g.done, told(&step.label, how)),
                    Told::Failed => format!("{} {}", g.failed, told(&step.label, how)),
                };
                lines.extend(plain(&text, Style::new()));
                if let Some(why) = &step.why {
                    lines.extend(plain(&format!("  {why}"), theme.attention));
                }
            }
        }
        Detail::Diagnostics => {
            let counts = format!(
                "task {}\nattempts {} {} recovered from {} crash(es)",
                run.id, report.attempts, g.sep, report.recoveries
            );
            lines.extend(plain(&counts, theme.muted));
            for step in &report.steps {
                let text = format!("{:<16} {}", outcome(&step.status), step.label);
                lines.extend(plain(&text, theme.muted));
                if let Some(why) = &step.why {
                    lines.extend(plain(&format!("{:<16} {why}", ""), theme.attention));
                }
            }
            for failure in &report.failures {
                lines.extend(plain(
                    &format!("call failed      {failure}"),
                    theme.attention,
                ));
            }
        }
    }
    if !report.children.is_empty() {
        lines.push(Line::default());
        lines.push(Line::styled("HELPERS", theme.muted));
        for (index, child) in report.children.iter().enumerate() {
            let chosen = index == page.helper;
            let mark = if chosen { g.pointer } else { " " };
            let text = format!(
                "{mark} @{} {} {} {} {}",
                child.agent,
                g.sep,
                label(child.status),
                g.sep,
                child.input
            );
            let style = if chosen { theme.accent } else { Style::new() };
            let mut line = Line::styled(fit(&text, width.saturating_sub(6), g.ellipsis), style);
            if let Some(face) = app.face(theme, &child.agent) {
                line.spans.insert(0, Span::raw(" "));
                line.spans.insert(0, face);
            }
            lines.push(line);
        }
    }
    lines
}

fn lens_head(view: &ContextView, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("@{}", view.agent), theme.accent),
            Span::styled(
                format!(" {} step {} of {}", g.sep, view.call, view.calls),
                theme.muted,
            ),
        ]),
        inspector::bar(theme, view, width.min(60)),
    ];
    let dot = if theme.unicode { "·" } else { "." };
    lines.push(Line::styled(
        format!(
            "{dot} reserved for the answer {}",
            inspector::kilo(view.reserved_output)
        ),
        theme.muted,
    ));
    let counted = match view.reported_input {
        Some(measured) => format!(
            "given about {}, counted by the provider; it can hold {}",
            super::kit::tokens(measured),
            super::kit::tokens(view.budget)
        ),
        None => format!(
            "given about {}, a rough count; it can hold {}",
            super::kit::tokens(view.estimated),
            super::kit::tokens(view.budget)
        ),
    };
    lines.extend(
        wrap(&counted, width)
            .into_iter()
            .map(|l| Line::styled(l, theme.muted)),
    );
    if let Some(cached) = view.cached_input {
        lines.push(Line::styled(
            format!(
                "{} of them were already with the provider, which is cheaper",
                super::kit::tokens(cached)
            ),
            theme.muted,
        ));
    }
    let shortened = view.blocks.iter().filter(|b| b.kind == "summary").count();
    if shortened > 0 {
        lines.push(Line::styled(
            format!(
                "{} shortened to fit; the originals are kept",
                super::kit::many(shortened, "earlier part")
            ),
            theme.attention,
        ));
    }
    let moved = view
        .blocks
        .iter()
        .filter(|b| b.state != protocol::BlockState::Current)
        .count();
    if moved > 0 {
        lines.push(Line::styled(
            format!(
                "{} changed or withdrawn since this was sent",
                super::kit::many(moved, "note")
            ),
            theme.attention,
        ));
    }
    if view.redone > 0 {
        lines.push(Line::styled(
            format!(
                "redone {} because information changed",
                super::kit::many(view.redone, "time")
            ),
            theme.attention,
        ));
    }
    if let Some(reason) = &view.reason {
        lines.extend(
            wrap(reason, width)
                .into_iter()
                .map(|l| Line::styled(l, theme.attention)),
        );
    }
    lines
}

fn lens_body(
    page: &TaskPage,
    view: &ContextView,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = vec![sections(theme, page), Line::default()];
    lines.extend(lens_head(view, theme, width));
    lines.push(Line::default());
    lines.extend(shares(theme, view, width));
    lines.push(Line::default());
    for block in &view.blocks {
        let name = match block.kind.as_str() {
            "tools" => "tools",
            "turn" => "step",
            "change" => "added",
            "summary" => "shortened",
            "file" => "attached file",
            "note" | "rule" => "memory",
            other => other,
        };
        let head = format!("{name} {} ~{} {} {}", g.sep, block.tokens, g.sep, block.why);
        lines.push(Line::styled(fit(&head, width, g.ellipsis), theme.accent));
        let state = output::block_state(block.state);
        for line in wrap(&format!("{}{state}", block.text), width.saturating_sub(2)) {
            lines.push(Line::raw(format!("  {line}")));
        }
    }
    lines
}

fn shares(theme: &Theme, view: &ContextView, width: usize) -> Vec<Line<'static>> {
    let sums = inspector::totals(view);
    let most = sums.iter().copied().max().unwrap_or(0);
    let styles = inspector::styles(theme);
    let cells = width.saturating_sub(24).min(28);
    inspector::PARTS
        .iter()
        .enumerate()
        .filter(|(index, _)| sums[*index] > 0)
        .map(|(index, name)| {
            Line::from(vec![
                Span::styled(
                    format!("{} ", inspector::glyph(theme, index)),
                    styles[index],
                ),
                Span::raw(format!("{name:<14}")),
                Span::styled(format!("~{:<6}", inspector::kilo(sums[index])), theme.muted),
                Span::styled(kit::meter(theme, sums[index], most, cells), styles[index]),
            ])
        })
        .collect()
}

pub(super) fn shortcuts(page: &TaskPage) -> Vec<(KeyCode, String)> {
    if page.lens.is_some() {
        return vec![(KeyCode::Char('c'), "close what it was given".to_owned())];
    }
    let lettered = |hint: String| {
        let (key, does) = hint.split_once(' ')?;
        let mut letters = key.chars();
        let letter = letters.next().filter(|_| letters.next().is_none())?;
        Some((KeyCode::Char(letter), does.to_owned()))
    };
    hints(page).into_iter().filter_map(lettered).collect()
}

fn keys(page: &TaskPage, sep: &str) -> String {
    if page.confirming {
        return format!(
            "stop this task and its helpers? finished steps stay done {sep} enter stop {sep} esc keep"
        );
    }
    if page.lens.is_some() {
        return format!("left/right call {sep} up/down scroll {sep} esc back");
    }
    super::view::held(&hints(page).join(&format!(" {sep} ")), sep)
}

fn hints(page: &TaskPage) -> Vec<String> {
    let run = &page.report.run;
    let mut keys = vec!["c what it was given".to_owned()];
    if !page.report.approvals.is_empty() {
        keys.push("a answer".to_owned());
    } else if let Some(kept) = &page.kept {
        let auto = if kept.auto {
            "a stop asking again by itself"
        } else {
            "a ask again by itself when it changes"
        };
        keys.push(auto.to_owned());
    }
    if !page.report.children.is_empty() {
        keys.push("enter helper".to_owned());
    }
    keys.push(
        match page.detail {
            Detail::Summary => "d steps",
            Detail::Steps => "d technical details",
            Detail::Diagnostics => "d answer",
        }
        .to_owned(),
    );
    if run.parent.is_none() {
        let verb = if unfinished(run.status) {
            "o watch live".to_owned()
        } else {
            format!("o talk to @{}", run.agent)
        };
        keys.push(verb);
    }
    if unfinished(run.status) {
        keys.push("s stop".to_owned());
    }
    if let Some(objective) = &page.report.objective {
        if unfinished(run.status) {
            keys.push("e change the goal".to_owned());
        }
        for (key, label) in [
            ('p', "pause"),
            ('r', "allow twice as much"),
            ('y', "mark it as done"),
        ] {
            if super::objective::steer(objective, run, key).is_some() {
                let label = if key == 'p' && objective.stop.is_some() {
                    "resume"
                } else {
                    label
                };
                keys.push(format!("{key} {label}"));
            }
        }
    }
    if undoable(&page.report) {
        keys.push("z undo its changes".to_owned());
    }
    if resumable(run) {
        keys.push("u continue".to_owned());
    }
    if keepable(run) {
        keys.push("k check again".to_owned());
        if !broke(page.kept.as_deref()).is_empty() {
            keys.push("r do it again".to_owned());
        }
    }
    if super::sure::deletable(run) {
        keys.push("x delete".to_owned());
    }
    keys
}

pub(super) fn draw_page(
    app: &App,
    page: &TaskPage,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    focused: bool,
) {
    let width = usize::from(area.width);
    let style = if page.confirming {
        theme.attention
    } else {
        theme.muted
    };
    let hint = if focused {
        keys(page, theme.glyphs.sep)
    } else {
        "enter opens this task".to_owned()
    };
    let keys = wrap(&hint, width);
    let pinned = (keys.len() as u16).min(area.height);
    let above = area.height - pinned;
    let lines = match &page.lens {
        Some(view) => lens_body(page, view, theme, width),
        None => body(app, page, theme, width),
    };
    let most = lines.len().saturating_sub(usize::from(above));
    let helpers = page.report.children.len();
    let skip = if page.lens.is_none() && page.helper > 0 && page.scroll == 0 {
        let chosen = lines.len().saturating_sub(helpers) + page.helper;
        (chosen + 1).saturating_sub(usize::from(above))
    } else {
        usize::from(page.scroll).min(most)
    };
    let shown: Vec<Line<'static>> = lines.into_iter().skip(skip).collect();
    frame.render_widget(
        Paragraph::new(shown),
        Rect::new(area.x, area.y, area.width, above),
    );
    let keys: Vec<Line<'static>> = keys.into_iter().map(|k| Line::styled(k, style)).collect();
    frame.render_widget(
        Paragraph::new(keys),
        Rect::new(area.x, area.y + above, area.width, pinned),
    );
}

fn kept_section(theme: &Theme, kept: &KeptView, width: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let tone = |holding| match holding {
        Holding::Holds => theme.muted,
        _ => theme.attention,
    };
    let mut changed: Vec<&str> = kept
        .items
        .iter()
        .flat_map(|item| item.changed.iter().map(String::as_str))
        .collect();
    changed.sort_unstable();
    changed.dedup();
    let named: Vec<String> = kept
        .items
        .iter()
        .filter(|item| !item.changed.is_empty())
        .map(output::by)
        .collect();
    let mut title = output::holding_word(kept.holding).to_owned();
    if !changed.is_empty() {
        let how = match kept.holding {
            Holding::Holds => ", but not the quoted lines",
            _ => "",
        };
        let by = match named.as_slice() {
            [first, rest @ ..] if rest.iter().all(|by| by == first) => first.as_str(),
            _ => "",
        };
        title.push_str(&format!(
            " {} {} changed{by}{how}",
            g.sep,
            changed.join(", ")
        ));
    }
    if let Some(place) = &kept.unread {
        title.push_str(&format!(" {} could not read {place}", g.sep));
    }
    if kept.unwatched {
        title.push_str(&format!(" {} not watched, press alt+k to check", g.sep));
    }
    if !broke(Some(kept)).is_empty() {
        title.push_str(&format!(" {} alt+r to redo", g.sep));
    }
    let mut rows = vec![(title, tone(kept.holding))];
    if kept.auto {
        let auto = "redoes itself when this stops being true, up to 3 times a day";
        rows.push((auto.to_owned(), theme.muted));
    }
    if let Some(why) = &kept.blocked {
        rows.push((format!("waiting: {why}"), theme.attention));
    }
    if kept.items.len() > 1 || kept.items.iter().any(|item| item.quote.is_some()) {
        for item in &kept.items {
            let mark = match item.holding {
                Holding::Broken => g.failed,
                Holding::Holds | Holding::Unproven | Holding::Changed => g.option,
            };
            let by = match output::by(item) {
                by if by.is_empty() => by,
                by => format!(" {} changed{by}", g.sep),
            };
            let row = format!("  {mark} {}{by}", item.text);
            rows.push((row, tone(item.holding)));
            if let Some(quote) = &item.quote {
                let was = if item.holding == Holding::Broken {
                    "was "
                } else {
                    ""
                };
                rows.push((format!("    {was}\"{quote}\""), theme.muted));
            }
        }
    }
    let mut lines: Vec<Line<'static>> = rows
        .into_iter()
        .flat_map(|(text, style)| {
            wrap(&text, width)
                .into_iter()
                .map(move |line| Line::styled(line, style))
        })
        .collect();
    lines.push(Line::default());
    lines
}

fn sections(theme: &Theme, page: &TaskPage) -> Line<'static> {
    let current = match (&page.lens, page.detail) {
        (Some(_), _) => 3,
        (None, Detail::Summary) => 0,
        (None, Detail::Steps) => 1,
        (None, Detail::Diagnostics) => 2,
    };
    let spans = ["answer", "steps", "technical details", "what it was given"]
        .into_iter()
        .enumerate()
        .flat_map(|(index, name)| {
            let (text, style) = if index == current {
                (format!("[ {name} ]"), theme.accent)
            } else {
                (format!("  {name}  "), theme.muted)
            };
            [Span::styled(text, style), Span::raw(" ")]
        });
    Line::from(spans.collect::<Vec<_>>())
}
