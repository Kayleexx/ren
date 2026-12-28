use super::{
    app::App,
    attention, kit,
    layout::centered,
    tasks::state,
    theme::{Figure, Theme, ends, fit},
    view::companion,
};
use protocol::state::RunState;
use ratatui::{
    Frame,
    layout::Rect,
    text::{Line, Span},
};

pub(super) const STARTERS: [(&str, &str); 3] = [
    ("help me understand this codebase", "reads files"),
    ("add tests for code that has none", "you review first"),
    ("give it a bigger job", "opens /goal"),
];
const STEPS: [&str; 2] = [
    "give a task, review the change,",
    "then apply or discard it.",
];
const WORDMARK: &str = "r e n .";
const MOTTO: &str = "work. remember. continue.";

fn greeting(app: &App, theme: &Theme) -> (String, String) {
    let working = app.busy();
    let (title, subtitle) = if app.exploring {
        (
            "welcome to ren. meet main.",
            "Send anything to see an example.".to_owned(),
        )
    } else if app.runs.is_empty() {
        let safe = match app.edit_mode() {
            "" => "Until you apply, nothing is written.",
            _ => "This agent writes without review.",
        };
        ("what are we working on?", safe.to_owned())
    } else if !app.runs.iter().any(|run| run.agent == app.selected) && working == 0 {
        (
            "what are we working on?",
            "Your agents are ready.".to_owned(),
        )
    } else if working == 0 {
        ("hey, you're back.", "Nothing is running.".to_owned())
    } else {
        let subtitle = format!("{working} working {} progress saved", theme.glyphs.sep);
        ("hey, you're back.", subtitle)
    };
    let name = &app.prefs.name;
    let title = match (name.is_empty(), title) {
        (false, "hey, you're back.") => format!("welcome back, {name}."),
        (false, "what are we working on?") => format!("what are we working on, {name}?"),
        _ => title.to_owned(),
    };
    (title, app.pet.says().map_or(subtitle, str::to_owned))
}

fn starters(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let mut lines = vec![kit::section(theme, "  START WITH")];
    lines.extend(STARTERS.iter().enumerate().map(|(index, (text, does))| {
        let chosen = app.starter == Some(index);
        let room = width.saturating_sub(does.len() + 5);
        let text = fit(text, room, theme.glyphs.ellipsis);
        let pad = width.saturating_sub(4 + text.chars().count() + does.len());
        let style = if chosen { theme.accent } else { theme.strong };
        kit::row(
            theme,
            chosen,
            vec![
                Span::styled(text, style),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled((*does).to_owned(), theme.muted),
            ],
            width,
        )
    }));
    lines
}

fn recent(app: &App, theme: &Theme, width: u16, limit: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let room = usize::from(width);
    let mut lines = attention::away(app, theme, room, limit.min(5), None);
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.push(kit::section(theme, "RECENT"));
    let runs = app.runs.iter().filter(|r| r.parent.is_none());
    lines.extend(runs.take(limit).map(|run| {
        let (mark, style) = match run.status {
            RunState::Completed => super::sidebar::helper_mark(app, theme, run, 0),
            RunState::Failed | RunState::Cancelled => ("!", theme.attention),
            RunState::Queued | RunState::Running | RunState::Waiting => (g.online, theme.accent),
        };
        let who = format!("@{} {} {}", run.agent, g.sep, state(run));
        let space = room.saturating_sub(who.chars().count() + 4);
        ends(
            vec![
                Span::styled(format!("{mark} "), style),
                Span::raw(fit(&run.input, space, g.ellipsis)),
            ],
            vec![Span::styled(who, theme.muted)],
            width,
        )
    }));
    lines
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let (title, subtitle) = greeting(app, theme);
    let width = area.width.min(64);
    let area = Rect::new(
        area.x + (area.width - width) / 2,
        area.y,
        width,
        area.height,
    );
    let new = app.runs.is_empty();
    let figure: Option<Figure> = (app.prefs.mascot && !new).then(|| companion(app));
    let mut words = vec![Line::styled(WORDMARK, theme.accent)];
    if !new {
        words.push(Line::styled(MOTTO, theme.muted));
    }
    words.extend([
        Line::default(),
        Line::styled(title, theme.strong),
        Line::styled(subtitle, theme.muted),
    ]);
    if new {
        words.push(Line::default());
        words.extend(STEPS.map(|step| Line::styled(step, theme.strong)));
    }
    let mut lines = Vec::new();
    let mut seat = None;
    match figure {
        Some(figure)
            if usize::from(area.height) >= theme.creature_rows() + 7 && area.width >= 48 =>
        {
            let mut picture = theme.figure(figure);
            let art = picture.iter().map(Line::width).max().unwrap_or(0);
            seat = Some((art as u16, picture.len() as u16));
            let top = picture.len().saturating_sub(words.len() + 1) / 2;
            for (row, line) in picture.iter_mut().enumerate() {
                let Some(text) = row.checked_sub(top).and_then(|at| words.get(at)) else {
                    continue;
                };
                let room = usize::from(area.width).saturating_sub(art + 3);
                line.spans
                    .push(Span::raw(" ".repeat(art + 3 - line.width())));
                line.spans.push(Span::styled(
                    fit(&text.to_string(), room, theme.glyphs.ellipsis),
                    text.style,
                ));
            }
            lines.extend(picture);
        }
        _ => lines.extend(words),
    }
    lines.push(Line::default());
    let limit = usize::from(area.height)
        .saturating_sub(lines.len() + 2)
        .clamp(1, 6);
    if app.runs.is_empty() {
        lines.extend(starters(app, theme, usize::from(area.width)));
    } else {
        lines.extend(recent(app, theme, area.width, limit));
    }
    if lines.len() > usize::from(area.height) && seat.is_some() {
        let drop = seat.map_or(0, |(_, rows)| usize::from(rows) + 1);
        lines.drain(..drop.min(lines.len()));
        seat = None;
    }
    let top = centered(frame, area, lines);
    if let Some((width, rows)) = seat {
        theme.seat(Rect::new(area.x, area.y + top, width, rows), area);
    }
}
