use super::model_name;
use crate::output::clean;
use crate::tui::app::{App, Click};
use crate::tui::intent;
use crate::tui::intent::Intent;
use crate::tui::theme::{Theme, ends, fit};
use protocol::AgentName;
use ratatui::Frame;
use ratatui::crossterm::event::KeyCode;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

const PLACEHOLDER: &str = "Message";
const MAX_INPUT_LINES: usize = 5;

pub(super) struct Input {
    pub(super) lines: Vec<Line<'static>>,
    pub(super) cursor: (u16, u16),
}

fn attached(app: &App, theme: &Theme, room: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    app.preview
        .1
        .iter()
        .map(|file| {
            let range = match (file.from, file.to) {
                (Some(from), Some(to)) if from != to => format!(" lines {from}-{to}"),
                (Some(from), _) => format!(" line {from}"),
                _ => String::new(),
            };
            let (text, style) = match &file.problem {
                Some(problem) => (format!("@{}: {problem}", file.path), theme.attention),
                None => (
                    format!(
                        "attaches {}{range} {} {}, {:.1} KB",
                        file.path,
                        g.sep,
                        crate::tui::kit::many(file.lines, "line"),
                        file.bytes as f64 / 1024.0
                    ),
                    theme.muted,
                ),
            };
            Line::styled(fit(&text, room, g.ellipsis), style)
        })
        .collect()
}

pub(super) fn input_lines(app: &App, theme: &Theme, width: u16) -> Input {
    let g = theme.glyphs;
    let room = usize::from(width).saturating_sub(6);
    let mut lines = attached(app, theme, room);
    let above = lines.len() as u16;
    if app.composer.is_empty() {
        let hint = match &app.composer.helper {
            Some(helper) => format!("What should @{helper} do? esc makes it a normal message"),
            None => format!("{PLACEHOLDER} @{}{}", app.selected, g.ellipsis),
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.accent),
            Span::styled(fit(&hint, room, g.ellipsis), theme.muted),
        ]));
        return Input {
            lines,
            cursor: (above, 0),
        };
    }
    let (rows, row, column) = app.composer.rows(room);
    let skip = (row + 1).saturating_sub(MAX_INPUT_LINES);
    let selection = app.composer.selection().unwrap_or_default();
    for (number, range) in rows.iter().enumerate().skip(skip).take(MAX_INPUT_LINES) {
        let mark = if number == 0 { g.pointer } else { " " };
        let start = selection.start.clamp(range.start, range.end);
        let end = selection.end.clamp(range.start, range.end);
        let part = |a: usize, b: usize| clean(&app.composer[a..b]);
        lines.push(Line::from(vec![
            Span::styled(format!("{mark} "), theme.accent),
            Span::raw(part(range.start, start)),
            Span::styled(part(start, end), theme.selected),
            Span::raw(part(end, range.end)),
        ]));
    }
    Input {
        lines,
        cursor: (above + (row - skip) as u16, column as u16),
    }
}

pub(super) fn composer_height(input: &Input, area: Rect) -> u16 {
    let lines = input.lines.len() as u16;
    match (area.width >= 40 && area.height >= 14, area.height >= 6) {
        (true, _) => lines + 3,
        (false, true) => lines + 2,
        (false, false) => lines + 1,
    }
}

fn recipient(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let here = Span::styled(format!("@{}", app.selected), theme.accent);
    let other = |lead: &'static str, agent: &AgentName| {
        vec![
            Span::styled(lead, theme.attention),
            Span::styled(format!("@{agent}"), theme.accent),
        ]
    };
    let asking = |helper: &AgentName| {
        let mut spans = other("ask ", helper);
        spans.extend([Span::styled(" for ", theme.muted), here.clone()]);
        spans
    };
    match app.intent() {
        Intent::Delegate(helper, _) => asking(&helper),
        Intent::SendTo(agent, _) if agent != app.selected => other("send to ", &agent),
        Intent::Switch(agent) if agent != app.selected => other("switch to ", &agent),
        Intent::UnknownAgent(name) if app.choices().is_empty() => vec![Span::styled(
            format!("no agent @{}", clean(name)),
            theme.attention,
        )],
        Intent::Send(text) if intent::sizable(text) => {
            vec![here, Span::styled("  a bigger job? try /goal", theme.muted)]
        }
        _ => match &app.composer.helper {
            Some(helper) => asking(helper),
            None => vec![here],
        },
    }
}

pub(super) fn draw_composer(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    input: &Input,
) {
    let g = theme.glyphs;
    let boxed = area.height >= input.lines.len() as u16 + 3 && area.width >= 40;
    let mut who = Vec::new();
    if let Some(face) = app.face(theme, &app.selected) {
        who.extend([face, Span::raw(" ")]);
    }
    who.extend(recipient(app, theme));
    let inner = if boxed {
        let rect = Rect::new(area.x, area.y, area.width, area.height - 1);
        theme.panel(frame, rect, theme.surface)
    } else {
        Rect::new(
            area.x,
            area.y + 1.min(area.height),
            area.width,
            area.height.saturating_sub(1),
        )
    };
    let mut title = vec![Span::raw(" ")];
    title.extend(who);
    title.push(Span::raw(" "));
    let width: usize = title.iter().map(Span::width).sum();
    let place = if boxed {
        Rect::new(
            area.x + 2,
            area.y,
            (width as u16).min(area.width.saturating_sub(4)),
            1,
        )
    } else {
        Rect::new(area.x, area.y, area.width, 1.min(area.height))
    };
    frame.render_widget(
        Paragraph::new(Line::from(title).style(theme.surface)),
        place,
    );
    frame.render_widget(Paragraph::new(input.lines.clone()), inner);
    if boxed {
        let (sep, more) = (g.sep, g.more);
        let keys = if app.composer.is_empty() {
            let ask = match app.agents.len() {
                0 | 1 => String::new(),
                _ => format!(" {sep} ask someone {more}"),
            };
            format!(
                "to @{} {more} {sep} + file{ask} {sep} actions",
                app.selected
            )
        } else {
            format!("alt+enter new line {sep} ctrl+e editor {sep} ctrl+p previous")
        };
        let changed = app.payer_changed();
        let about = match &app.workspace {
            _ if let Some(changed) = changed => {
                format!("{changed} {sep} nothing was sent {sep} /model")
            }
            Some(w) if area.width >= 72 => {
                let model = app.model().unwrap_or(&w.model);
                let edits = match app.edit_mode() {
                    "" => String::new(),
                    mode => format!(" {sep} {mode}"),
                };
                let place = match model.is_local() {
                    true => format!(" {sep} on this computer"),
                    false => String::new(),
                };
                let full = format!("{}{place}{edits}", model_name(model));
                let needed = full.chars().count() + keys.chars().count() + 14;
                match needed > usize::from(area.width) {
                    true if !edits.is_empty() => app.edit_mode().to_owned(),
                    _ => full,
                }
            }
            _ => app.edit_mode().to_owned(),
        };
        let tone = match changed {
            Some(_) => theme.attention,
            None => theme.muted,
        };
        let room = usize::from(area.width).saturating_sub(about.chars().count() + 14);
        let row = ends(
            vec![
                Span::raw(" "),
                Span::styled(fit(&keys, room, g.ellipsis), theme.muted),
            ],
            vec![
                Span::styled(format!("{about}  "), tone),
                Span::styled(format!("enter {} ", g.enter), theme.accent),
            ],
            area.width,
        );
        let below = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        frame.render_widget(Paragraph::new(row), below);
        if app.composer.is_empty() {
            composer_targets(theme, below, &keys, sep, &app.selected);
        } else {
            theme.target(
                Rect::new(below.right().saturating_sub(9), below.y, 8, 1),
                Click::Key(KeyCode::Enter),
            );
        }
    }
    if app.overlay.is_none() {
        let (row, column) = input.cursor;
        let x = inner.x + (2 + column).min(inner.width.saturating_sub(1));
        let y = inner.y + row.min(inner.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
}

fn composer_targets(theme: &Theme, row: Rect, keys: &str, sep: &str, agent: &AgentName) {
    let names = [
        (format!("to @{agent} {}", theme.glyphs.more), Click::Picker),
        ("+ file".to_owned(), Click::Key(KeyCode::Char('@'))),
        (
            format!("ask someone {}", theme.glyphs.more),
            Click::Act("ask"),
        ),
        ("actions".to_owned(), Click::Key(KeyCode::Char('/'))),
    ];
    let gap = format!(" {sep} ").chars().count() as u16;
    let mut at = row.x + 1;
    for (label, click) in names {
        let width = label.chars().count() as u16;
        if keys.contains(&label) {
            theme.target(Rect::new(at, row.y, width, 1).intersection(row), click);
            at += width + gap;
        }
    }
}
