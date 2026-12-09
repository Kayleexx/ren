use super::{
    app::{App, unfinished},
    inspector,
    tasks::label,
    theme::{Theme, fit},
    view::{company, status},
};
use crate::tui::avatar::Mood;
use protocol::{AgentView, RunId, RunView, state::RunState};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::{HashMap, HashSet};

pub(super) const WIDTH: u16 = 30;
pub(super) const STRIP: u16 = 3;
const HELPERS_SHOWN: usize = 5;
const CREATURE_ROWS: usize = 5;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Asking,
    Working,
    Chosen,
    Recent,
    Rest,
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    if !app.prefs.rail {
        strip(app, theme, frame, area);
        return;
    }
    let width = usize::from(area.width);
    let rows = usize::from(area.height);
    let header = Line::from(vec![
        Span::styled("WORKSPACE", theme.muted),
        Span::raw(" ".repeat(width.saturating_sub(10))),
        Span::styled(if theme.unicode { "«" } else { "<" }, theme.muted),
    ]);
    let [top, body] = ratatui::layout::Layout::vertical([
        ratatui::layout::Constraint::Length(1),
        ratatui::layout::Constraint::Min(0),
    ])
    .areas(area);
    frame.render_widget(Paragraph::new(header), top);

    let creature = app.prefs.mascot && rows >= 22;
    let mut lines = if creature {
        company(app, theme, false)
    } else {
        Vec::new()
    };
    if creature {
        lines.push(Line::default());
    }
    let context = context(app, theme, width);
    let context_rows = context.len();
    let runtime = if app.usage_visible() {
        app.usage.lines(theme, width)
    } else {
        Vec::new()
    };
    let used = lines.len() + 1;
    let wanted_tail = context_rows + runtime.len();
    let room = rows.saturating_sub(used + 1);
    let tail = if room >= wanted_tail + 5 {
        wanted_tail
    } else if room >= context_rows + 5 {
        context_rows
    } else {
        0
    };
    let agents = agents(app, theme, width, room.saturating_sub(tail));
    lines.extend(agents);
    if tail >= context_rows {
        lines.extend(context);
    }
    if tail > context_rows {
        lines.extend(runtime);
    }
    frame.render_widget(Paragraph::new(lines), body);
    if creature {
        theme.seat(
            Rect::new(body.x, body.y, super::view::CAT, CREATURE_ROWS as u16),
            body,
        );
    }
}

fn strip(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let g = theme.glyphs;
    let mut lines = vec![Line::styled(
        if theme.unicode { "»" } else { ">" },
        theme.muted,
    )];
    lines.push(Line::default());
    for agent in app
        .agents
        .iter()
        .take(usize::from(area.height).saturating_sub(3))
    {
        let (mark, style) = mark(app, theme, agent, rank_of(app, agent), 0);
        let chosen = agent.name == app.selected;
        let tick = if chosen { g.pointer } else { " " };
        lines.push(Line::from(vec![
            Span::styled(mark, style),
            Span::styled(tick, theme.accent),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn rank_of(app: &App, agent: &AgentView) -> Rank {
    if app
        .attention
        .approvals()
        .iter()
        .any(|a| a.agent == agent.name)
    {
        Rank::Asking
    } else if app.current_run(&agent.name).is_some() {
        Rank::Working
    } else if agent.name == app.selected {
        Rank::Chosen
    } else if matches!(app.mood(agent), Mood::Done | Mood::Failed) {
        Rank::Recent
    } else {
        Rank::Rest
    }
}

fn mark(
    app: &App,
    theme: &Theme,
    agent: &AgentView,
    rank: Rank,
    offset: usize,
) -> (&'static str, Style) {
    let g = theme.glyphs;
    match (rank, app.mood(agent)) {
        (Rank::Asking, _) => (g.alert, theme.attention),
        (Rank::Working, _) => (app.spin(theme, offset), theme.accent),
        (_, Mood::Failed) => (g.failed, theme.error),
        (_, Mood::Done) => (g.done, theme.accent),
        _ => (g.offline, theme.muted),
    }
}

pub(super) fn helper_mark(
    app: &App,
    theme: &Theme,
    run: &RunView,
    offset: usize,
) -> (&'static str, Style) {
    let g = theme.glyphs;
    match run.status {
        RunState::Completed => (g.done, theme.accent),
        RunState::Failed => (g.failed, theme.error),
        RunState::Cancelled => (g.offline, theme.muted),
        RunState::Queued => (g.offline, theme.muted),
        RunState::Waiting => (g.alert, theme.attention),
        RunState::Running => (app.spin(theme, offset), theme.attention),
    }
}

fn agents(app: &App, theme: &Theme, width: usize, rows: usize) -> Vec<Line<'static>> {
    if rows < 3 || app.agents.len() < 2 {
        return Vec::new();
    }
    let g = theme.glyphs;
    let mut tops: HashMap<&str, &RunView> = HashMap::new();
    for run in app.runs.iter().filter(|r| r.parent.is_none()) {
        if unfinished(run.status) {
            tops.insert(run.agent.as_str(), run);
        } else {
            tops.entry(run.agent.as_str()).or_insert(run);
        }
    }
    let nested: HashSet<&str> = tops
        .iter()
        .filter(|(name, run)| unfinished(run.status) || **name == app.selected.as_str())
        .flat_map(|(_, run)| helpers(app, run.id))
        .map(|r| r.agent.as_str())
        .filter(|name| !tops.get(name).is_some_and(|run| unfinished(run.status)))
        .collect();
    let mut ranked: Vec<(Rank, &AgentView)> = app
        .agents
        .iter()
        .filter(|a| a.name == app.selected || !nested.contains(a.name.as_str()))
        .map(|agent| (rank_of(app, agent), agent))
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);

    let mut out = vec![Line::styled("AGENTS", theme.muted)];
    let mut shown = 0;
    let named: HashSet<&str> = app.agents.iter().map(|a| a.name.as_str()).collect();
    for (rank, agent) in &ranked {
        let chosen = agent.name == app.selected;
        let run = tops
            .get(agent.name.as_str())
            .copied()
            .filter(|run| unfinished(run.status) || chosen);
        let helpers = run.map_or_else(Vec::new, |run| helpers(app, run.id));
        let shown_helpers = helpers.len().min(HELPERS_SHOWN);
        let used =
            1 + usize::from(chosen) + shown_helpers + usize::from(helpers.len() > shown_helpers);
        if out.len() + used > rows.saturating_sub(1) && shown > 0 {
            break;
        }
        shown += 1;
        let (symbol, symbol_style) = mark(app, theme, agent, *rank, shown);
        let (state, state_style) = status(app, theme, agent);
        let room = width.saturating_sub(3);
        if chosen {
            let bar = if theme.unicode { "▌" } else { "|" };
            let name = format!(
                "{bar} {}",
                fit(&agent.name.to_string(), room.saturating_sub(1), g.ellipsis)
            );
            let mut first = vec![Span::styled(name, theme.accent.patch(theme.selected))];
            let spare = width.saturating_sub(first[0].width());
            first.push(Span::styled(" ".repeat(spare), theme.selected));
            out.push(Line::from(first));
            let text = format!("  {symbol} {state}");
            let mut second = vec![
                Span::styled("  ", theme.selected),
                Span::styled(symbol.to_owned(), symbol_style.patch(theme.selected)),
                Span::styled(
                    format!(" {}", fit(state, room.saturating_sub(2), g.ellipsis)),
                    state_style.patch(theme.selected),
                ),
            ];
            let spare = width.saturating_sub(text.chars().count());
            second.push(Span::styled(" ".repeat(spare), theme.selected));
            out.push(Line::from(second));
        } else {
            let state_room = state.chars().count();
            let name_room = room.saturating_sub(state_room + 1).max(4);
            let name = fit(&agent.name.to_string(), name_room, g.ellipsis);
            let pad = room.saturating_sub(name.chars().count() + state_room);
            out.push(Line::from(vec![
                Span::styled(format!("{symbol} "), symbol_style),
                Span::styled(name, theme.strong),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled(state, state_style),
            ]));
        }
        let last = shown_helpers.saturating_sub(1);
        for (offset, helper) in helpers.iter().take(shown_helpers).enumerate() {
            let elbow = match (
                theme.unicode,
                offset == last && helpers.len() == shown_helpers,
            ) {
                (false, _) => "`- ",
                (true, true) => "└─ ",
                (true, false) => "├─ ",
            };
            let (symbol, style) = helper_mark(app, theme, helper, offset);
            let known = named.contains(helper.agent.as_str());
            let who = if known {
                helper.agent.to_string()
            } else {
                "helper".to_owned()
            };
            let state = label(helper.status);
            let name_room = width.saturating_sub(6 + state.chars().count()).max(4);
            let name = fit(&who, name_room, g.ellipsis);
            let pad = width.saturating_sub(
                1 + elbow.chars().count() + 2 + name.chars().count() + state.chars().count(),
            );
            out.push(Line::from(vec![
                Span::styled(format!(" {elbow}"), theme.muted),
                Span::styled(format!("{symbol} "), style),
                Span::styled(name, Style::new()),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled(state, theme.muted),
            ]));
        }
        if helpers.len() > shown_helpers {
            let more = format!("   {} {} more", g.ellipsis, helpers.len() - shown_helpers);
            out.push(Line::styled(more, theme.muted));
        }
    }
    if shown < ranked.len() {
        let more = format!("{} {} more in Team", g.ellipsis, ranked.len() - shown);
        out.push(Line::styled(more, theme.muted));
    }
    out.push(Line::default());
    out
}

fn context(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let Some(view) = app.inspected.as_ref().and_then(|i| i.context.as_deref()) else {
        return Vec::new();
    };
    let mut lines = vec![Line::styled("CONTEXT", theme.muted)];
    lines.push(inspector::bar(theme, view, width.saturating_sub(1)));
    lines.push(Line::styled(inspector::used(view), theme.muted));
    lines.push(Line::default());
    lines
}

pub(super) fn helpers(app: &App, parent: RunId) -> Vec<&RunView> {
    let mut all: Vec<&RunView> = app
        .runs
        .iter()
        .filter(|r| r.parent == Some(parent))
        .collect();
    all.sort_by_key(|r| r.created_at);
    let mut kept: Vec<&RunView> = Vec::with_capacity(all.len());
    for run in all {
        match kept
            .iter_mut()
            .find(|k| k.agent == run.agent && k.input == run.input)
        {
            Some(earlier) => *earlier = run,
            None => kept.push(run),
        }
    }
    kept
}

pub(super) fn swarm(app: &App, theme: &Theme, width: usize) -> Option<Line<'static>> {
    if app.wide.get() {
        return None;
    }
    let run = app.active_run()?;
    let helpers = helpers(app, run.id);
    if helpers.is_empty() {
        return None;
    }
    let mut spans = Vec::new();
    for (offset, helper) in helpers.iter().enumerate() {
        let (symbol, style) = helper_mark(app, theme, helper, offset);
        spans.push(Span::styled(format!("{symbol} "), style));
        spans.push(Span::styled(format!("{}  ", helper.agent), theme.muted));
    }
    let mut line = Line::from(spans);
    while line.width() > width && line.spans.len() > 2 {
        line.spans.truncate(line.spans.len() - 2);
    }
    Some(line)
}
