use super::{CAT, company, duration, pad_top};
use crate::output;
use crate::tui::app::{Anchor, App, elapsed};
use crate::tui::markdown::Block as Part;
use crate::tui::tasks::{Told, told};
use crate::tui::theme::{Theme, wrap};
use crate::tui::{attention, execution, inline, markdown, sidebar, steps};
use protocol::state::RunState;
use protocol::{Role, RunId};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

pub(super) fn conversation(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    wide: bool,
) {
    let g = theme.glyphs;
    let area = if wide {
        pad_top(area)
    } else {
        let mut area = area;
        if let Some(bar) = sidebar::bar(app, theme, usize::from(area.width)) {
            let [top, _, rest] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(u16::from(area.height >= 10)),
                Constraint::Min(0),
            ])
            .areas(area);
            frame.render_widget(Paragraph::new(bar), top);
            area = rest;
        }
        let rows = theme.small_rows() as u16;
        if area.height >= rows + 10 && app.prefs.mascot {
            let [talk, below] = Layout::vertical([Constraint::Min(0), Constraint::Length(rows)])
                .spacing(1)
                .areas(area);
            frame.render_widget(Paragraph::new(company(app, theme, true)), below);
            let wide = if theme.images.is_some() { CAT / 2 } else { CAT };
            theme.seat(Rect::new(below.x, below.y, wide, rows), below);
            talk
        } else {
            area
        }
    };
    let width = usize::from(area.width);
    let mut transcript = Transcript::default();
    let push = |lines: &mut Vec<Line<'static>>, text: &str, prefix: &str, style: Style| {
        let indent = prefix.chars().count();
        for (number, part) in wrap(text, width.saturating_sub(indent))
            .into_iter()
            .enumerate()
        {
            let lead = if number == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(indent)
            };
            lines.push(Line::from(vec![
                Span::styled(lead, theme.muted),
                Span::styled(part, style),
            ]));
        }
    };
    let mut walk = steps::Walk::default();
    let mut labelled: Option<RunId> = None;
    for (position, message) in app.conversation.iter().enumerate() {
        let mut lines = Vec::new();
        transcript.begin(message.run);
        match message.role {
            Role::User => {
                if position > 0 {
                    push(&mut lines, "", "", Style::new());
                }
                lines.extend(user_block(theme, &message.content, width));
            }
            Role::Assistant => {
                if let Some(report) = &message.report {
                    labelled = Some(message.run);
                    lines.push(Line::default());
                    lines.extend(inline::report_header(app, theme, report));
                } else if labelled != Some(message.run) {
                    labelled = Some(message.run);
                    let who = app
                        .runs
                        .iter()
                        .find(|r| r.id == message.run)
                        .map_or_else(|| app.selected.to_string(), |r| r.agent.to_string());
                    lines.push(Line::default());
                    let face = protocol::AgentName::try_from(who.clone())
                        .ok()
                        .and_then(|name| app.face(theme, &name));
                    let mut spans: Vec<Span<'static>> =
                        face.into_iter().flat_map(|f| [f, Span::raw(" ")]).collect();
                    spans.push(Span::styled(who, theme.accent));
                    lines.push(Line::from(spans));
                }
                steps::lines(
                    app,
                    theme,
                    message,
                    width,
                    &mut walk,
                    transcript.height,
                    &mut lines,
                );
                let content = match &message.report {
                    Some(_) => message
                        .content
                        .split_once('\n')
                        .map_or(message.content.as_str(), |(_, said)| said),
                    None => &message.content,
                };
                if !content.is_empty() {
                    transcript.text(&mut lines);
                    let inner = width.saturating_sub(2);
                    transcript.parts(markdown::render(theme, content, inner, app.raw));
                }
            }
            Role::System | Role::Tool => {}
        }
        let next = app.conversation.get(position + 1);
        if next.is_some_and(|next| next.run == message.run) {
            transcript.text(&mut lines);
            continue;
        }
        let live = app.live.get(&message.run);
        let run = app.runs.iter().find(|r| r.id == message.run);
        // What the daemon recorded, unless this client has heard something newer.
        let waiting = live
            .and_then(|l| l.waiting.as_deref())
            .or_else(|| run.and_then(|r| r.waiting.as_deref()));
        let took = app
            .runs
            .iter()
            .find(|r| r.id == message.run)
            .map(|r| duration(elapsed(r.created_at)));
        let clock = took.map_or_else(String::new, |t| format!(" {} {t}", g.sep));
        match message.run_status {
            RunState::Failed => {
                let reason = app
                    .runs
                    .iter()
                    .find(|r| r.id == message.run)
                    .and_then(|r| r.error.as_deref())
                    .unwrap_or("task failed");
                push(&mut lines, reason, "  ! ", theme.error);
            }
            RunState::Cancelled => push(&mut lines, "cancelled", "  ! ", theme.attention),
            RunState::Queued => {
                let ahead = if waiting.is_none() {
                    format!(
                        " {} /now <message> goes first {} /now alone moves this up",
                        g.sep, g.sep
                    )
                } else {
                    String::new()
                };
                let status = format!("{}{clock}{ahead}", waiting.unwrap_or("queued"));
                push(&mut lines, &status, "  ", theme.muted);
            }
            RunState::Running | RunState::Waiting => {
                if let Some(earlier) = live.map(|l| l.earlier).filter(|n| *n > 0) {
                    let said = format!("{} {earlier} earlier step(s)", g.ellipsis);
                    push(&mut lines, &said, "  ", theme.muted);
                }
                let mut stored: Vec<&str> = app
                    .conversation
                    .iter()
                    .filter(|m| m.run == message.run)
                    .flat_map(|m| m.tools.iter().map(String::as_str))
                    .collect();
                for activity in live.iter().flat_map(|l| l.activity.iter()) {
                    let done = activity
                        .strip_prefix("✓ ")
                        .or_else(|| activity.strip_prefix("✗ "));
                    if let Some(at) = stored.iter().position(|call| Some(*call) == done) {
                        stored.swap_remove(at);
                        continue;
                    }
                    let activity = match activity.split_once(' ') {
                        Some((mark @ ("✓" | "✗"), call)) => {
                            let how = if mark == "✓" {
                                Told::Done
                            } else {
                                Told::Failed
                            };
                            format!("{mark} {}", told(call, how))
                        }
                        _ => activity.clone(),
                    };
                    push(&mut lines, &activity, "  ", theme.muted);
                }
                if let Some(draft) = live.map(|l| &l.draft).filter(|d| !d.is_empty()) {
                    push(&mut lines, "draft, not yet accepted", "  ", theme.attention);
                    transcript.text(&mut lines);
                    let inner = width.saturating_sub(2);
                    transcript.parts(markdown::render(theme, draft, inner, app.raw));
                }
                let doing = match live {
                    Some(l) if !l.draft.is_empty() => "writing",
                    Some(l) if l.answered => "working",
                    _ => "waiting for the model",
                };
                let status = format!("{}{clock}", waiting.unwrap_or(doing));
                push(&mut lines, &status, "  ", theme.muted);
            }
            RunState::Completed => {
                let changed = run.is_some_and(|run| run.changed > 0);
                if let Some(told) = output::false_claim(&message.content, changed) {
                    push(&mut lines, told, "  ! ", theme.attention);
                }
                if let Some((run, took, at)) = app.finished
                    && run == message.run
                {
                    // Bright for a moment, then it settles.
                    let fresh = app.pet.now.saturating_duration_since(at).as_secs() < 2;
                    let style = if fresh { theme.accent } else { theme.muted };
                    let done = format!("done {} {}", g.sep, duration(took.as_secs()));
                    push(&mut lines, &done, &format!("  {} ", g.done), style);
                }
            }
        }
        if message.report.is_none() {
            lines.extend(attention::tree(app, theme, message.run, width));
        }
        if let Some(approval) = app
            .pending_here()
            .filter(|a| attention::under(app, a.run, message.run))
        {
            let (rows, hits) = inline::permission(app, theme, approval, width, true);
            transcript.mark(lines.len(), hits);
            lines.extend(rows);
        }
        let (rows, hits) = inline::kept_rows(app, theme, message.run, width);
        transcript.mark(lines.len(), hits);
        lines.extend(rows);
        if next.is_none() {
            let (rows, hits) = inline::busy_actions(app, theme, width);
            transcript.mark(lines.len(), hits);
            lines.extend(rows);
            let (rows, hits) = inline::report_actions(app, theme, width);
            transcript.mark(lines.len(), hits);
            lines.extend(rows);
        }
        if let Some(inspected) = app
            .inspected
            .as_ref()
            .filter(|i| i.report.run.id == message.run)
        {
            lines.extend(execution::card(theme, &inspected.report, width));
        }
        transcript.text(&mut lines);
    }
    app.steps.groups.set(walk.ordinal);
    transcript.focus = walk.focus_line;
    transcript.draw(app, theme, frame, area);
}

fn user_block(theme: &Theme, text: &str, width: usize) -> Vec<Line<'static>> {
    let bar = if theme.unicode { "▎" } else { "|" };
    let inner = width.saturating_sub(3).max(1);
    wrap(text, inner)
        .into_iter()
        .map(|part| {
            let pad = inner.saturating_sub(part.chars().count());
            Line::from(vec![
                Span::styled(format!("{bar} "), theme.accent.patch(theme.surface)),
                Span::styled(part, theme.strong.patch(theme.surface)),
                Span::styled(" ".repeat(pad + 1), theme.surface),
            ])
        })
        .collect()
}

enum Chunk {
    Own(Vec<Line<'static>>),
    Rendered(Part),
}

impl Chunk {
    fn len(&self) -> usize {
        match self {
            Self::Own(lines) => lines.len(),
            Self::Rendered(part) => part.len,
        }
    }
}

// Only the lines on screen are copied out; cached answers are shared, not rebuilt.
#[derive(Default)]
struct Transcript {
    chunks: Vec<Chunk>,
    /// Each message's run, its position within that run and its first line.
    starts: Vec<(RunId, usize, usize)>,
    height: usize,
    focus: Option<(usize, usize)>,
    hits: Vec<inline::Hit>,
}

impl Transcript {
    fn mark(&mut self, pending: usize, hits: Vec<inline::Hit>) {
        let base = self.height + pending;
        self.hits.extend(
            hits.into_iter()
                .map(|(line, x, width, click)| (base + line, x, width, click)),
        );
    }

    fn begin(&mut self, run: RunId) {
        let nth = self.starts.iter().filter(|s| s.0 == run).count();
        self.starts.push((run, nth, self.height));
    }

    fn push(&mut self, chunk: Chunk) {
        self.height += chunk.len();
        self.chunks.push(chunk);
    }

    fn text(&mut self, lines: &mut Vec<Line<'static>>) {
        if !lines.is_empty() {
            self.push(Chunk::Own(std::mem::take(lines)));
        }
    }

    fn parts(&mut self, parts: Vec<Part>) {
        for part in parts {
            self.push(Chunk::Rendered(part));
        }
    }

    // The line to show first: the newest page, or where the reader's anchor now falls.
    fn top(&self, app: &App, rows: usize, width: u16) -> usize {
        let bottom = self.height.saturating_sub(rows);
        let anchored = app.reading.anchor.get().and_then(|anchor| {
            let at = self
                .starts
                .iter()
                .position(|s| s.0 == anchor.run && s.1 == anchor.nth)?;
            let start = self.starts[at].2;
            let end = self.starts.get(at + 1).map_or(self.height, |s| s.2);
            // Text only grows at its end, so lines move only when the width changes.
            let line = if width == anchor.width {
                anchor.line
            } else {
                anchor.line * (end - start) / anchor.height.max(1)
            };
            Some(start + line)
        });
        let moved = app.reading.pending.replace(0);
        let top = anchored
            .unwrap_or(bottom)
            .saturating_add_signed(-moved)
            .min(bottom);
        let top = match self.focus {
            Some((line, _)) if line < top => line,
            Some((line, len)) if line + len > top + rows => {
                (line + len).saturating_sub(rows).min(line)
            }
            _ => top,
        };
        // Scrolling to the end follows again; a message that merely grew does not.
        let follow = top >= bottom && (anchored.is_none() || moved < 0);
        let anchor = (!follow && self.height > rows).then(|| {
            let at = self.starts.iter().rposition(|s| s.2 <= top)?;
            let (run, nth, start) = self.starts[at];
            let end = self.starts.get(at + 1).map_or(self.height, |s| s.2);
            Some(Anchor {
                run,
                nth,
                line: top - start,
                height: end - start,
                width,
            })
        });
        app.reading.anchor.set(anchor.flatten());
        top
    }

    fn draw(&self, app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
        let rows = usize::from(area.height);
        let top = self.top(app, rows, area.width);
        for (line, x, width, click) in &self.hits {
            let (line, x, width) = (*line, *x, *width);
            if line >= top && line < top + rows {
                let at = Rect::new(area.x + x, area.y + (line - top) as u16, width, 1);
                theme.target(at.intersection(area), click.clone());
            }
        }
        let mut visible: Vec<Line<'static>> = Vec::with_capacity(rows);
        let mut start = 0;
        for chunk in &self.chunks {
            let end = start + chunk.len();
            if end > top {
                let from = top.saturating_sub(start);
                let take = rows - visible.len();
                match chunk {
                    Chunk::Own(lines) => {
                        visible.extend(lines.iter().skip(from).take(take).cloned());
                    }
                    Chunk::Rendered(part) => {
                        let lines = part.lines[..part.len].iter().skip(from).take(take);
                        visible.extend(lines.map(|line| {
                            let mut spans = vec![Span::raw("  ")];
                            spans.extend(line.spans.iter().cloned());
                            Line::from(spans).style(line.style)
                        }));
                    }
                }
            }
            if visible.len() >= rows {
                break;
            }
            start = end;
        }
        frame.render_widget(Paragraph::new(visible), area);
    }
}
