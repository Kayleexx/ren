use super::{
    app::{App, Click, Overlay, elapsed, unfinished},
    kit,
    memory::ago,
    tasks,
    theme::{Theme, fit},
};
use protocol::{RunId, RunView};
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};

const RAIL: u16 = 36;
const WIDE: u16 = 90;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, body: Rect) -> Vec<u16> {
    let (query, index, typing) = match &app.overlay {
        Some(Overlay::History { query, index }) => (query.as_str(), *index, true),
        _ => ("", app.run_index, false),
    };
    let page = match &app.overlay {
        Some(Overlay::Task(page)) => Some(page),
        _ => None,
    };
    let top = u16::from(body.height >= 12);
    let padded = |area: Rect| Rect::new(area.x, area.y + top, area.width, area.height - top);
    if body.width < WIDE {
        let area = padded(body);
        match page {
            Some(page) => tasks::draw_page(app, page, theme, frame, area, true),
            None => list(app, theme, frame, area, query, Chosen::At(index), typing),
        }
        return Vec::new();
    }
    let split = kit::split_rail(theme, frame, body, RAIL);
    let chosen = page.map_or(Chosen::At(index), |page| Chosen::Run(page.report.run.id));
    list(app, theme, frame, padded(split.rail), query, chosen, typing);
    let found = tasks::matching(&app.runs, query);
    let mut main = padded(split.main);
    main.width = main.width.min(118);
    let preview = app
        .peek
        .as_deref()
        .filter(|peek| found.get(index).is_some_and(|r| r.id == peek.report.run.id));
    match (page, preview) {
        (Some(page), _) => tasks::draw_page(app, page, theme, frame, main, true),
        (None, Some(peek)) => tasks::draw_page(app, peek, theme, frame, main, false),
        (None, None) => {
            let text = if app.runs.is_empty() {
                "No tasks yet. Give an agent something to do in work."
            } else if found.is_empty() {
                "No task matches."
            } else {
                "Reading the record."
            };
            frame.render_widget(Paragraph::new(Line::styled(text, theme.muted)), main);
        }
    }
    vec![split.joint]
}

#[derive(Clone, Copy)]
enum Chosen {
    At(usize),
    Run(RunId),
}

fn list(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    query: &str,
    chosen: Chosen,
    typing: bool,
) {
    let g = theme.glyphs;
    let width = usize::from(area.width);
    let found = tasks::matching(&app.runs, query);
    let search = match (typing, query.is_empty()) {
        (false, true) => Line::styled("  / search tasks", theme.muted),
        (true, true) => Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.accent),
            Span::styled("type to search", theme.muted),
        ]),
        _ => Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.accent),
            Span::raw(fit(query, width.saturating_sub(2), g.ellipsis)),
        ]),
    };
    let mut lines = Vec::new();
    let mut spots = Vec::new();
    let mut at = 0;
    let mut group = None;
    for (position, run) in found.iter().enumerate() {
        let running = unfinished(run.status);
        if group != Some(running) {
            group = Some(running);
            if position > 0 {
                lines.push(Line::default());
            }
            let name = if running { "  RUNNING" } else { "  FINISHED" };
            lines.push(kit::section(theme, name));
        }
        let selected = match chosen {
            Chosen::At(index) => index == position,
            Chosen::Run(id) => id == run.id,
        };
        if selected {
            at = lines.len();
        }
        spots.push((
            lines.len(),
            match chosen {
                Chosen::At(_) => Click::Row(position),
                Chosen::Run(_) => Click::Run(run.id),
            },
        ));
        lines.push(row(app, theme, run, selected, width));
    }
    if found.is_empty() {
        let none = if app.runs.is_empty() {
            "  no tasks yet"
        } else {
            "  no task matches"
        };
        lines.push(Line::styled(none, theme.muted));
    }
    let room = usize::from(area.height.saturating_sub(2)).max(1);
    let skip = (at + 1).saturating_sub(room);
    let mut shown = vec![search, Line::default()];
    shown.extend(lines.into_iter().skip(skip).take(room));
    frame.render_widget(Paragraph::new(shown), area);
    for (line, click) in spots {
        if let Some(offset) = line.checked_sub(skip).filter(|offset| *offset < room) {
            theme.target(
                Rect::new(area.x, area.y + 2 + offset as u16, area.width, 1),
                click,
            );
        }
    }
}

fn row(app: &App, theme: &Theme, run: &RunView, chosen: bool, width: usize) -> Line<'static> {
    let (symbol, tone) = tasks::state_mark(app, theme, run);
    let who = format!("@{}", run.agent);
    let when = ago(elapsed(run.created_at))
        .replace(" ago", "")
        .replace("just now", "now");
    let nested = if run.parent.is_some() { "  " } else { "" };
    let tag = match (run.outdated, run.repaired) {
        (true, _) => "out of date  ",
        (false, true) => "repaired  ",
        (false, false) => "",
    };
    let tail = tag.len() + who.chars().count() + when.chars().count() + 2;
    let room = width.saturating_sub(tail + nested.len() + 5).max(6);
    let text = fit(&run.input, room, theme.glyphs.ellipsis);
    let used = 4 + nested.len() + Span::raw(text.as_str()).width() + tail;
    kit::row(
        theme,
        chosen,
        vec![
            Span::styled(format!("{symbol} "), tone),
            Span::raw(format!("{nested}{text}")),
            Span::raw(" ".repeat(width.saturating_sub(used).max(1))),
            Span::styled(tag, theme.attention),
            Span::styled(format!("{who}  "), theme.muted),
            Span::styled(when, theme.muted),
        ],
        width,
    )
}
