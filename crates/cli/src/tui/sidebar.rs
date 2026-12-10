use super::{
    app::{App, elapsed, unfinished},
    execution, inspector, kit,
    memory::ago,
    tasks::label,
    theme::{Background, Theme, fit},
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
const PORTRAIT_ROWS: usize = 5;
const HISTORY_SHOWN: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Asking,
    Working,
    Chosen,
    Recent,
    Rest,
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect, extras: bool) {
    if !app.prefs.rail {
        strip(app, theme, frame, area);
        return;
    }
    let width = usize::from(area.width);
    let rows = usize::from(area.height);
    let context = if extras {
        context(app, theme, width)
    } else {
        Vec::new()
    };
    let graph = if rows >= 36 { 4 } else { 1 };
    let runtime = if extras && app.usage_visible() {
        app.usage.lines(theme, width, graph)
    } else {
        Vec::new()
    };
    let history = history(app, theme, width);
    let pictured = app.prefs.mascot && rows >= 18;
    let smallest = if pictured { PORTRAIT_ROWS + 3 } else { 5 };
    let mut room = rows.saturating_sub(smallest);
    let mut take = |block: &Vec<Line<'static>>| {
        let fits = !block.is_empty() && block.len() <= room;
        if fits {
            room -= block.len();
        }
        fits
    };
    let show_context = take(&context);
    let show_runtime = take(&runtime);
    let show_history = take(&history);
    let used = [
        (show_context, context.len()),
        (show_runtime, runtime.len()),
        (show_history, history.len()),
    ]
    .iter()
    .filter(|(shown, _)| *shown)
    .map(|(_, len)| len)
    .sum::<usize>();
    let (mut lines, portrait) = agents(app, theme, width, rows - used, pictured);
    if show_history {
        lines.extend(history);
    }
    let tail =
        if show_context { context.len() } else { 0 } + if show_runtime { runtime.len() } else { 0 };
    let spare = rows.saturating_sub(lines.len() + tail);
    if show_context || show_runtime {
        lines.extend(std::iter::repeat_n(Line::default(), spare));
    }
    if show_context {
        lines.extend(context);
    }
    if show_runtime {
        lines.extend(runtime);
    }
    frame.render_widget(Paragraph::new(lines), area);
    if let Some(at) = portrait {
        theme.seat(
            Rect::new(
                area.x + 1,
                area.y + at as u16,
                super::view::CAT,
                PORTRAIT_ROWS as u16,
            )
            .intersection(area),
            area,
        );
    }
}

pub(super) fn aside(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let width = usize::from(area.width);
    let rows = usize::from(area.height);
    let mut lines = context(app, theme, width);
    if app.usage_visible() {
        lines.extend(
            app.usage
                .lines(theme, width, if rows >= 30 { 4 } else { 1 }),
        );
    }
    if let Some(inspected) = &app.inspected {
        lines.push(kit::section(theme, "THIS TASK"));
        lines.extend(execution::tree(app, theme, &inspected.report, width));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn history(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let finished: Vec<&RunView> = app
        .runs
        .iter()
        .filter(|r| r.parent.is_none() && !unfinished(r.status))
        .take(HISTORY_SHOWN)
        .collect();
    if finished.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![kit::heading(theme, "HISTORY", "ctrl+l", width)];
    for run in finished {
        let (symbol, style) = helper_mark(app, theme, run, 0);
        let when = ago(elapsed(run.created_at))
            .replace(" ago", "")
            .replace("just now", "now");
        let room = width.saturating_sub(when.chars().count() + 5);
        let task = fit(&run.input, room, theme.glyphs.ellipsis);
        let pad = width.saturating_sub(4 + Span::raw(task.as_str()).width() + when.chars().count());
        lines.push(Line::from(vec![
            Span::styled(format!("  {symbol} "), style),
            Span::raw(task),
            Span::raw(" ".repeat(pad)),
            Span::styled(when, theme.muted),
        ]));
    }
    lines.push(Line::default());
    lines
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

fn agents(
    app: &App,
    theme: &Theme,
    width: usize,
    rows: usize,
    pictured: bool,
) -> (Vec<Line<'static>>, Option<usize>) {
    if rows < 3 || app.agents.is_empty() {
        return (Vec::new(), None);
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

    let mut out = vec![kit::heading(
        theme,
        "AGENTS",
        &app.agents.len().to_string(),
        width,
    )];
    let mut portrait = None;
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
        let big = chosen && pictured;
        let own = match (chosen, big) {
            (_, true) => PORTRAIT_ROWS + 1,
            (true, false) => 2,
            _ => 1,
        };
        let used = own + shown_helpers + usize::from(helpers.len() > shown_helpers);
        if out.len() + used > rows.saturating_sub(1) && shown > 0 {
            break;
        }
        shown += 1;
        let (symbol, symbol_style) = mark(app, theme, agent, *rank, shown);
        let (state, state_style) = status(app, theme, agent);
        if big {
            out.push(Line::default());
            portrait = Some(out.len());
            out.extend(pictured_row(app, theme, agent, width, symbol, symbol_style));
        } else if chosen {
            out.push(kit::row(
                theme,
                true,
                vec![Span::styled(agent.name.to_string(), theme.accent)],
                width,
            ));
            out.push(kit::row(
                theme,
                true,
                vec![
                    Span::styled(format!("{symbol} "), symbol_style),
                    Span::styled(state, state_style),
                ],
                width,
            ));
        } else {
            let mut spans = vec![Span::styled(format!("{symbol} "), symbol_style)];
            if let Some(face) = app.face(theme, &agent.name) {
                spans.extend([face, Span::raw(" ")]);
            }
            let taken: usize = spans.iter().map(Span::width).sum::<usize>() + 2;
            let state_width = state.chars().count();
            let room = width.saturating_sub(taken + state_width + 1).max(4);
            let name = fit(agent.name.as_str(), room, g.ellipsis);
            let pad = width.saturating_sub(taken + Span::raw(name.as_str()).width() + state_width);
            spans.extend([
                Span::styled(name, theme.strong),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled(state, state_style),
            ]);
            out.push(kit::row(theme, false, spans, width));
        }
        let last = shown_helpers.saturating_sub(1);
        for (offset, helper) in helpers.iter().take(shown_helpers).enumerate() {
            let end = offset == last && helpers.len() == shown_helpers;
            let elbow = match (theme.unicode, end) {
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
            let mut spans = vec![
                Span::styled(format!("  {elbow}"), theme.muted),
                Span::styled(format!("{symbol} "), style),
            ];
            if let Some(face) = app.face(theme, &helper.agent) {
                spans.extend([face, Span::raw(" ")]);
            }
            let taken: usize = spans.iter().map(Span::width).sum();
            let state = label(helper.status);
            let room = width
                .saturating_sub(taken + state.chars().count() + 1)
                .max(4);
            let name = fit(&who, room, g.ellipsis);
            let pad = width
                .saturating_sub(taken + Span::raw(name.as_str()).width() + state.chars().count());
            spans.extend([
                Span::raw(name),
                Span::raw(" ".repeat(pad.max(1))),
                Span::styled(state, theme.muted),
            ]);
            out.push(Line::from(spans));
        }
        if helpers.len() > shown_helpers {
            let more = format!("     {} {} more", g.ellipsis, helpers.len() - shown_helpers);
            out.push(Line::styled(more, theme.muted));
        }
        if big {
            out.push(Line::default());
        }
    }
    if shown < ranked.len() {
        let more = format!("  {} {} more in Team", g.ellipsis, ranked.len() - shown);
        out.push(Line::styled(more, theme.muted));
    }
    out.push(Line::default());
    (out, portrait)
}

fn pictured_row(
    app: &App,
    theme: &Theme,
    agent: &AgentView,
    width: usize,
    symbol: &'static str,
    symbol_style: Style,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let (state, state_style) = status(app, theme, agent);
    let mut picture = company(app, theme, false);
    let said = (picture.len() > PORTRAIT_ROWS)
        .then(|| picture.pop())
        .flatten();
    let art = usize::from(super::view::CAT) + 1;
    let room = width.saturating_sub(art + 2);
    let words = [
        Vec::new(),
        vec![Span::styled(
            fit(agent.name.as_str(), room, g.ellipsis),
            theme.accent,
        )],
        vec![
            Span::styled(format!("{symbol} "), symbol_style),
            Span::styled(fit(state, room.saturating_sub(2), g.ellipsis), state_style),
        ],
    ];
    let mut words = words.into_iter();
    let mut lines: Vec<Line<'static>> = picture
        .into_iter()
        .take(PORTRAIT_ROWS)
        .map(|line| {
            let used = line.width();
            let mut spans = vec![Span::styled(
                kit::bar_glyph(theme),
                theme.accent.bg_of(theme.selected),
            )];
            spans.extend(line.spans);
            spans.push(Span::raw(" ".repeat(art.saturating_sub(used + 1))));
            spans.extend(words.next().unwrap_or_default());
            let taken: usize = spans.iter().map(Span::width).sum();
            spans.push(Span::raw(" ".repeat(width.saturating_sub(taken))));
            for span in &mut spans {
                span.style = span.style.bg_of(theme.selected);
            }
            Line::from(spans)
        })
        .collect();
    if let Some(said) = said {
        let text = fit(&said.to_string(), width.saturating_sub(2), g.ellipsis);
        lines.push(Line::styled(format!("  {text}"), theme.muted));
    }
    lines
}

fn context(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let Some(view) = app.inspected.as_ref().and_then(|i| i.context.as_deref()) else {
        return Vec::new();
    };
    let used = view.reported_input.unwrap_or(view.estimated);
    let about = if view.reported_input.is_some() {
        ""
    } else {
        "~"
    };
    let aside = format!(
        "{about}{}/{}",
        inspector::kilo(used),
        inspector::kilo(view.budget)
    );
    let mut lines = vec![kit::heading(theme, "CONTEXT", &aside, width)];
    lines.push(inspector::bar(theme, view, width));
    let styles = inspector::styles(theme);
    let mut legend = Vec::new();
    let mut taken = 0;
    for (index, tokens) in inspector::totals(view).into_iter().enumerate() {
        let name = inspector::PARTS[index];
        if tokens == 0 || taken + name.len() + 3 > width {
            continue;
        }
        taken += name.len() + 3;
        legend.push(Span::styled(inspector::glyph(theme, index), styles[index]));
        legend.push(Span::styled(format!(" {name} "), theme.muted));
    }
    lines.push(Line::from(legend));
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

pub(super) fn bar(app: &App, theme: &Theme, width: usize) -> Option<Line<'static>> {
    if app.agents.len() < 2 {
        return None;
    }
    let mut ranked: Vec<(Rank, &AgentView)> = app
        .agents
        .iter()
        .map(|agent| (rank_of(app, agent), agent))
        .collect();
    ranked.sort_by_key(|(rank, agent)| (agent.name != app.selected, *rank));
    let mut spans = Vec::new();
    let mut used = 0;
    for (offset, (rank, agent)) in ranked.into_iter().enumerate() {
        let chosen = agent.name == app.selected;
        let (symbol, style) = mark(app, theme, agent, rank, offset);
        let mut item = Vec::new();
        if chosen {
            item.push(Span::styled(kit::bar_glyph(theme), theme.accent));
        }
        if let Some(face) = app.face(theme, &agent.name) {
            item.extend([face, Span::raw(" ")]);
        }
        let name = if chosen { theme.accent } else { theme.muted };
        item.push(Span::styled(format!("{} ", agent.name), name));
        item.push(Span::styled(symbol, style));
        item.push(Span::raw("   "));
        let size: usize = item.iter().map(Span::width).sum();
        if used + size > width && offset > 0 {
            break;
        }
        used += size;
        spans.extend(item);
    }
    Some(Line::from(spans))
}
