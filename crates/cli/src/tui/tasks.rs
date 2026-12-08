//! Finding a task, reading it and stopping it. Everything shown is the daemon's record.

use super::{
    app::{App, unfinished},
    markdown,
    theme::{Theme, fit, window, wrap},
};
use crossterm::event::KeyCode;
use protocol::{RunId, RunReport, RunStep, RunView, state::RunState};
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
    runs.iter()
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
        .collect()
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
}

/// What a key on a task page asks the app to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Stay,
    Close,
    Open(RunId),
    Talk,
    Answer,
    Stop(RunId),
}

impl TaskPage {
    pub(super) fn new(report: Box<RunReport>) -> Self {
        Self {
            report,
            detail: Detail::default(),
            scroll: 0,
            helper: 0,
            confirming: false,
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
            _ => {}
        }
        Act::Stay
    }
}

/// A recorded step in plain words, or as recorded when it cannot be read.
fn described(step: &RunStep) -> String {
    let Some((tool, arguments)) = step.label.split_once(' ') else {
        return step.label.clone();
    };
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(arguments) else {
        return step.label.clone();
    };
    let of = |key: &str| arguments[key].as_str().unwrap_or(".").to_owned();
    match tool {
        "read_file" => format!("read {}", of("path")),
        "list_files" => format!("listed {}", of("path")),
        "search_files" => format!("searched for \"{}\"", of("query")),
        "calculate" => format!("calculated {}", of("expression")),
        "sha256" => "hashed a text".to_owned(),
        "delegate" => format!("asked @{}", of("agent")),
        "recall_memory" => format!("searched memory for \"{}\"", of("query")),
        "remember" => format!("noted: {}", of("content")),
        _ => step.label.clone(),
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
    let helper = if run.parent.is_some() {
        format!(" {} helping another task", g.sep)
    } else {
        String::new()
    };
    let mut head = vec![
        Span::styled(format!("@{}", run.agent), theme.accent),
        Span::styled(
            format!(" {} {}{helper}", g.sep, label(run.status)),
            theme.muted,
        ),
    ];
    if let Some(face) = app.face(theme, &run.agent) {
        head.splice(0..0, [face, Span::raw(" ")]);
    }
    let mut lines = vec![Line::from(head), Line::default()];
    lines.extend(plain(&format!("{} {}", g.pointer, run.input), theme.strong));
    lines.push(Line::default());
    let tools: Vec<&RunStep> = report
        .steps
        .iter()
        .filter(|s| s.label != "model call")
        .collect();
    match page.detail {
        Detail::Summary => {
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
                let text = format!("May already have happened: {}", described(step));
                lines.extend(plain(&text, theme.attention));
            }
        }
        Detail::Steps => {
            lines.push(Line::styled("WHAT IT DID", theme.muted));
            if tools.is_empty() {
                lines.push(Line::styled("no tools used", theme.muted));
            }
            for step in &tools {
                let text = format!("{} {} {}", described(step), g.sep, outcome(&step.status));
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

/// Only the keys that do something for this task.
fn keys(page: &TaskPage, sep: &str) -> String {
    if page.confirming {
        return format!(
            "stop this task and its helpers? finished steps stay done {sep} enter stop {sep} esc keep"
        );
    }
    let run = &page.report.run;
    let mut keys = Vec::new();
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
    keys.join(&format!(" {sep} "))
}

/// The task, with its keys pinned to the last rows.
pub(super) fn draw_page(
    app: &App,
    page: &TaskPage,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
) {
    let width = usize::from(area.width);
    let style = if page.confirming {
        theme.attention
    } else {
        theme.muted
    };
    let keys = wrap(&keys(page, theme.glyphs.sep), width);
    let pinned = (keys.len() as u16).min(area.height);
    let above = area.height - pinned;
    let lines = body(app, page, theme, width);
    // A chosen helper is always on screen; otherwise the user scrolls.
    let skip = if page.report.children.is_empty() {
        usize::from(page.scroll).min(lines.len().saturating_sub(usize::from(above)))
    } else {
        let chosen = lines.len() - page.report.children.len() + page.helper;
        (chosen + 1).saturating_sub(usize::from(above))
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

/// The searchable list of this workspace's latest tasks.
pub(super) fn history(
    app: &App,
    theme: &Theme,
    query: &str,
    index: usize,
    width: u16,
    room: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let width = usize::from(width);
    let found = matching(&app.runs, query);
    let search = if query.is_empty() {
        Span::styled("type to search", theme.muted)
    } else {
        Span::raw(fit(query, width.saturating_sub(2), g.ellipsis))
    };
    let mut lines = vec![
        Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.accent),
            search,
        ]),
        Line::default(),
    ];
    if found.is_empty() {
        let none = if app.runs.is_empty() {
            "no tasks yet"
        } else {
            "no task matches"
        };
        lines.push(Line::styled(none, theme.muted));
    }
    for position in window(index, found.len(), room.saturating_sub(3).max(1)) {
        let run = found[position];
        let chosen = position == index;
        let mark = if chosen { g.pointer } else { " " };
        let nested = if run.parent.is_some() { "  " } else { "" };
        let text = format!(
            "{mark} {:<10} {nested}@{:<12} {}",
            label(run.status),
            run.agent,
            run.input
        );
        let style = if chosen {
            theme.accent.patch(theme.selected)
        } else {
            Style::new()
        };
        lines.push(Line::styled(fit(&text, width, g.ellipsis), style));
    }
    lines
}
