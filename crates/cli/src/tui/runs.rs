use super::{
    app::{App, Click, Overlay, elapsed, unfinished},
    attention::{self, Needed},
    kit,
    memory::ago,
    tasks,
    theme::{Theme, fit, wrap},
};
use protocol::{RunId, RunView};
use ratatui::crossterm::event::KeyCode;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
    widgets::Paragraph,
};

const RAIL: u16 = 36;
const WIDE: u16 = 90;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, body: Rect) -> Vec<u16> {
    let (query, index, typing) = match app.page() {
        Some(Overlay::History { query, index }) => (query.as_str(), *index, true),
        _ => ("", app.run_index, false),
    };
    let page = match app.page() {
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
    let found = listed(app, query);
    let mut main = padded(split.main);
    main.width = main.width.min(118);
    let preview = app.peek.as_deref().filter(|peek| {
        let chosen = found.get(index).and_then(|item| item.run(app));
        chosen == Some(peek.report.run.id)
    });
    match (page, preview) {
        (Some(page), _) => tasks::draw_page(app, page, theme, frame, main, true),
        (None, Some(peek)) => tasks::draw_page(app, peek, theme, frame, main, false),
        (None, None) => {
            let text = if app.runs.is_empty() {
                "No tasks yet. Give an agent something to do in work."
            } else if found.is_empty() {
                "No task matches."
            } else {
                "Looking it up."
            };
            frame.render_widget(Paragraph::new(Line::styled(text, theme.muted)), main);
        }
    }
    vec![split.joint]
}

pub(super) enum Listed<'a> {
    Need {
        needed: Needed,
        label: String,
        later: bool,
    },
    Run(&'a RunView),
}

impl Listed<'_> {
    pub(super) fn run(&self, app: &App) -> Option<RunId> {
        match self {
            Self::Run(run) => Some(run.id),
            Self::Need { needed, .. } => match *needed {
                Needed::Answer(operation) => app.attention.approval(operation).map(|a| a.run),
                Needed::Decide(run) | Needed::Broke(run) | Needed::Review(run) => Some(run),
            },
        }
    }

    fn group(&self) -> &'static str {
        match self {
            Self::Need { later: false, .. } => "  NEEDS YOU",
            Self::Run(run) if unfinished(run.status) => "  WORKING",
            Self::Run(_) => "  EARLIER",
            Self::Need { later: true, .. } => "  LATER",
        }
    }
}

pub(super) fn listed<'a>(app: &'a App, query: &str) -> Vec<Listed<'a>> {
    let found = tasks::matching(&app.runs, query);
    if !query.is_empty() {
        return found.into_iter().map(Listed::Run).collect();
    }
    let need = |later| {
        move |(label, needed)| Listed::Need {
            needed,
            label,
            later,
        }
    };
    let now: Vec<Listed<'_>> = attention::needed(app)
        .into_iter()
        .map(need(false))
        .collect();
    let later: Vec<Listed<'_>> = attention::postponed(app)
        .into_iter()
        .map(need(true))
        .collect();
    let shown: Vec<RunId> = now
        .iter()
        .chain(&later)
        .filter_map(|item| item.run(app))
        .collect();
    let rest = found
        .into_iter()
        .filter(|run| !shown.contains(&run.id))
        .map(Listed::Run);
    now.into_iter().chain(later).chain(rest).collect()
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
    let found = listed(app, query);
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
    let mut group = "";
    for (position, item) in found.iter().enumerate() {
        if group != item.group() {
            group = item.group();
            if position > 0 {
                lines.push(Line::default());
            }
            lines.push(kit::section(theme, group));
        }
        let selected = match chosen {
            Chosen::At(index) => index == position,
            Chosen::Run(id) => item.run(app) == Some(id),
        };
        if selected {
            at = lines.len();
        }
        let click = match (chosen, item.run(app)) {
            (Chosen::Run(_), Some(id)) => Click::Run(id),
            _ => Click::Row(position),
        };
        spots.push((lines.len(), click));
        match item {
            Listed::Run(run) => lines.push(row(app, theme, run, selected, width)),
            Listed::Need { label, later, .. } => {
                let tone = if *later { theme.muted } else { theme.attention };
                let mut parts = wrap(label, width.saturating_sub(6).max(6)).into_iter();
                let head = vec![
                    Span::styled(format!("{} ", g.alert), tone),
                    Span::raw(parts.next().unwrap_or_default()),
                ];
                lines.push(kit::row(theme, selected, head, width));
                if let Some(rest) = parts.next() {
                    let rest = fit(&rest, width.saturating_sub(6), g.ellipsis);
                    lines.push(Line::styled(format!("    {rest}"), theme.muted));
                }
            }
        }
        let next = found.get(position + 1).map(Listed::group);
        let listing = matches!(chosen, Chosen::At(_));
        if matches!(item, Listed::Need { .. }) && listing && next != Some(group) {
            spots.push((lines.len(), Click::Key(KeyCode::Char('l'))));
            lines.push(Line::styled("    enter open, alt+l later", theme.muted));
        }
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
    let (symbol, tone) = super::sidebar::helper_mark(app, theme, run, 0);
    let who = format!("@{}", run.agent);
    let when = ago(elapsed(run.created_at))
        .replace(" ago", "")
        .replace("just now", "now");
    let nested = if run.parent.is_some() { "  " } else { "" };
    let tag = match (run.outdated, run.repaired) {
        (true, _) => "out of date?  ",
        (false, true) => "redone  ",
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
