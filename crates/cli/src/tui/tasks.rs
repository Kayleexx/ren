//! Finding a task, reading it and stopping it. Everything shown is the daemon's record.

use super::{
    app::elapsed,
    app::{App, unfinished},
    execution, inspector, kit, markdown,
    memory::ago,
    theme::{Theme, fit, wrap},
};
use crate::output;
use crossterm::event::KeyCode;
use protocol::{
    ContextView, ObjectiveView, RequirementState, RunId, RunReport, RunStep, RunView,
    state::RunState,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) fn label(status: RunState) -> &'static str {
    match status {
        RunState::Queued => "queued",
        RunState::Running => "working",
        RunState::Waiting => "waiting",
        RunState::Completed => "done",
        RunState::Failed => "failed",
        RunState::Cancelled => "cancelled",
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
            let text =
                format!("@{} {} {open} {}", run.agent, label(run.status), run.input).to_lowercase();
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
}

/// What a key on a task page asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Stay,
    Close,
    Open(RunId),
    Talk,
    Answer,
    Stop(RunId),
    Context(Option<u32>),
    Objective(RunId, protocol::ObjectiveAction),
    Continue(RunId),
}

impl TaskPage {
    pub(super) fn new(report: Box<RunReport>) -> Self {
        Self {
            report,
            detail: Detail::default(),
            scroll: 0,
            helper: 0,
            confirming: false,
            lens: None,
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
            KeyCode::Char('s') if unfinished(run.status) => self.confirming = true,
            KeyCode::Char('u') if resumable(run) => return Act::Continue(run.id),
            KeyCode::Char(key @ ('p' | 'r' | 'y')) => {
                if let Some(action) = self
                    .report
                    .objective
                    .as_ref()
                    .and_then(|o| steer(o, run, key))
                {
                    return Act::Objective(run.id, action);
                }
            }
            _ => {}
        }
        Act::Stay
    }
}

fn resumable(run: &RunView) -> bool {
    run.parent.is_none() && matches!(run.status, RunState::Failed | RunState::Cancelled)
}

fn steer(objective: &ObjectiveView, run: &RunView, key: char) -> Option<protocol::ObjectiveAction> {
    use protocol::ObjectiveAction::{Confirm, Pause, Raise, Resume};
    let live = unfinished(run.status);
    match key {
        'p' if live && objective.stop.is_some() => Some(Resume),
        'p' if live => Some(Pause),
        'r' if live => {
            let b = objective.budget;
            Some(Raise {
                budget: protocol::Budget {
                    tokens: b.tokens.saturating_mul(2),
                    calls: b.calls.map(|c| c.saturating_mul(2)),
                    active_secs: b.active_secs.saturating_mul(2),
                    deadline: None,
                    helpers: b.helpers,
                },
            })
        }
        'y' if run.status == RunState::Completed && !objective.confirmed => Some(Confirm),
        _ => None,
    }
}

fn objective_lines(
    objective: &ObjectiveView,
    run: &RunView,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = Vec::new();
    let state = match (objective.stop, run.status) {
        (_, RunState::Completed) if objective.confirmed => {
            ("done, confirmed by you".to_owned(), theme.accent)
        }
        (_, RunState::Completed) => ("done".to_owned(), theme.accent),
        (Some(stop), _) => (stop.explain().to_owned(), theme.attention),
        _ if objective.active_helpers() > 0 => (
            format!("working with {} helper(s)", objective.active_helpers()),
            theme.muted,
        ),
        _ => ("working".to_owned(), theme.muted),
    };
    let revision = if objective.revision > 1 {
        format!(" (revision {})", objective.revision)
    } else {
        String::new()
    };
    lines.push(Line::from(vec![
        Span::styled(format!("objective{revision} "), theme.strong),
        Span::styled(state.0, state.1),
    ]));
    if let Some(detail) = &objective.stop_detail {
        for line in wrap(detail, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), theme.muted));
        }
    }
    if objective.requirements.is_empty() {
        lines.push(Line::styled("  no requirements recorded yet", theme.muted));
    }
    for r in &objective.requirements {
        let (mark, tone) = match r.state {
            RequirementState::Done => (g.done, theme.accent),
            RequirementState::Pending => (g.option, theme.muted),
            RequirementState::Blocked => (g.alert, theme.attention),
            RequirementState::Dropped => ("-", theme.muted),
        };
        let mut how = r
            .support
            .map_or(r.state.as_str().to_owned(), |s| s.label().to_owned());
        if r.revision < objective.revision {
            how.push_str(", earlier goal");
        }
        if let Some(note) = &r.note {
            how.push_str(&format!(": {note}"));
        }
        let text = format!("{mark} {}  ({how})", r.text);
        for (index, line) in wrap(&text, width.saturating_sub(2)).into_iter().enumerate() {
            let style = if index == 0 { tone } else { theme.muted };
            lines.push(Line::styled(format!("  {line}"), style));
        }
    }
    let spent = objective.spent;
    let budget = objective.budget;
    let calls = budget
        .calls
        .map_or(format!("{} model calls", spent.calls), |c| {
            format!("{} of {c} model calls", spent.calls)
        });
    let mut used = format!(
        "used {} of {} tokens {} {calls} {} {} of {} min working",
        spent.tokens,
        budget.tokens,
        g.sep,
        g.sep,
        spent.active_secs / 60,
        budget.active_secs / 60,
    );
    if spent.cached_tokens > 0 {
        used.push_str(&format!(
            " {} {} tokens reused from cache",
            g.sep, spent.cached_tokens
        ));
    }
    if spent.uncertain_tokens > 0 {
        used.push_str(&format!(
            " {} {} counted for calls that were cut off",
            g.sep, spent.uncertain_tokens
        ));
    }
    if spent.unreported_calls > 0 {
        used.push_str(&format!(
            " {} {} call(s) estimated",
            g.sep, spent.unreported_calls
        ));
    }
    for line in wrap(&used, width) {
        lines.push(Line::styled(line, theme.muted));
    }
    lines.push(Line::default());
    lines
}

pub(super) fn described(label: &str) -> String {
    let Some((tool, arguments)) = label.split_once(' ') else {
        return label.to_owned();
    };
    let arguments: serde_json::Value = serde_json::from_str(arguments).unwrap_or_default();
    let of = |key: &str| arguments[key].as_str().unwrap_or(".").to_owned();
    match tool {
        "read_file" => format!("read {}", of("path")),
        "list_files" if of("path") == "." => "listed the workspace".to_owned(),
        "list_files" => format!("listed {}", of("path")),
        "search_files" => format!("searched files for \"{}\"", of("query")),
        "calculate" => format!("calculated {}", of("expression")),
        "sha256" => "hashed a text".to_owned(),
        "delegate" => format!("asked @{} for help", of("agent")),
        "recall_memory" => format!("searched memory for \"{}\"", of("query")),
        "remember" => format!("noted: {}", of("content")),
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
    let (symbol, tone) = state_mark(app, theme, run);
    let mut head = vec![Span::styled(
        format!("{symbol} {}", label(run.status)),
        tone,
    )];
    head.push(Span::styled(format!(" {} ", g.sep), theme.muted));
    if let Some(face) = app.face(theme, &run.agent) {
        head.extend([face, Span::raw(" ")]);
    }
    head.push(Span::styled(format!("@{}", run.agent), theme.accent));
    let mut about = vec![format!("started {}", ago(elapsed(run.created_at)))];
    if report.spent.model_calls > 0 {
        about.push(format!("{} model call(s)", report.spent.model_calls));
    }
    match report.repairs.len() {
        0 => {}
        1 => about.push("repaired once".to_owned()),
        n => about.push(format!("repaired {n} times")),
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
    if let Some(objective) = &report.objective {
        lines.extend(objective_lines(objective, run, theme, width));
    }
    lines.push(sections(theme, page));
    lines.push(Line::default());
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
            if let Some((text, good)) = super::inspector::validity(report) {
                let style = if good { theme.muted } else { theme.attention };
                lines.extend(plain(&format!("context: {text}"), style));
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
                    lines.extend(plain("No answer yet.", theme.muted));
                }
                (None, None, None) => lines.extend(plain("No answer was recorded.", theme.muted)),
            }
            for step in tools.iter().filter(|s| s.status == "needs_resolution") {
                let text = format!("May already have happened: {}", described(&step.label));
                lines.extend(plain(&text, theme.attention));
            }
            if !report.children.is_empty() || !report.repairs.is_empty() {
                lines.push(Line::default());
                lines.push(Line::styled("EXECUTION", theme.muted));
                lines.extend(execution::tree(app, theme, report, width));
            }
        }
        Detail::Steps => {
            lines.push(Line::styled("WHAT IT DID", theme.muted));
            if tools.is_empty() {
                lines.push(Line::styled("no tools used", theme.muted));
            }
            for step in &tools {
                let text = format!(
                    "{} {} {}",
                    described(&step.label),
                    g.sep,
                    outcome(&step.status)
                );
                lines.extend(plain(&text, Style::new()));
            }
        }
        Detail::Diagnostics => {
            let counts = format!(
                "task {}\nattempts {} {} recovered from {} crash(es)",
                run.id, report.attempts, g.sep, report.recoveries
            );
            lines.extend(plain(&counts, theme.muted));
            for step in &report.steps {
                let text = format!("{:<16} {}", step.status, step.label);
                lines.extend(plain(&text, theme.muted));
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
                format!(" {} model call {} of {}", g.sep, view.call, view.calls),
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
            "{measured} input tokens, measured by the provider (window {})",
            view.budget
        ),
        None => format!(
            "about {} input tokens, estimated, not measured (window {})",
            view.estimated, view.budget
        ),
    };
    lines.extend(
        wrap(&counted, width)
            .into_iter()
            .map(|l| Line::styled(l, theme.muted)),
    );
    if let Some(cached) = view.cached_input {
        lines.push(Line::styled(
            format!("{cached} of them came from the provider's cache"),
            theme.muted,
        ));
    }
    let shortened = view.blocks.iter().filter(|b| b.kind == "summary").count();
    if shortened > 0 {
        lines.push(Line::styled(
            format!("{shortened} earlier part(s) were shortened to fit; the originals are kept"),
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
            format!("{moved} note(s) changed or were withdrawn since this was sent"),
            theme.attention,
        ));
    }
    if view.redone > 0 {
        lines.push(Line::styled(
            format!(
                "repaired {} time(s) because information changed",
                view.redone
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

fn keys(page: &TaskPage, sep: &str) -> String {
    if page.confirming {
        return format!(
            "stop this task and its helpers? finished steps stay done {sep} enter stop {sep} esc keep"
        );
    }
    if page.lens.is_some() {
        return format!("left/right call {sep} up/down scroll {sep} esc back");
    }
    let run = &page.report.run;
    let mut keys = vec!["c context".to_owned()];
    if !page.report.approvals.is_empty() {
        keys.push("a answer".to_owned());
    }
    if !page.report.children.is_empty() {
        keys.push("enter helper".to_owned());
    }
    keys.push(
        match page.detail {
            Detail::Summary => "d steps",
            Detail::Steps => "d diagnostics",
            Detail::Diagnostics => "d summary",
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
        for (key, label) in [('p', "pause"), ('r', "double budget"), ('y', "confirm")] {
            if steer(objective, run, key).is_some() {
                let label = if key == 'p' && objective.stop.is_some() {
                    "resume"
                } else {
                    label
                };
                keys.push(format!("{key} {label}"));
            }
        }
    }
    if resumable(run) {
        keys.push("u continue".to_owned());
    }
    keys.join(&format!(" {sep} "))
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

fn sections(theme: &Theme, page: &TaskPage) -> Line<'static> {
    let current = match (&page.lens, page.detail) {
        (Some(_), _) => 3,
        (None, Detail::Summary) => 0,
        (None, Detail::Steps) => 1,
        (None, Detail::Diagnostics) => 2,
    };
    let spans = ["summary", "steps", "diagnostics", "context"]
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

pub(super) fn state_mark(app: &App, theme: &Theme, run: &RunView) -> (&'static str, Style) {
    super::sidebar::helper_mark(app, theme, run, 0)
}
