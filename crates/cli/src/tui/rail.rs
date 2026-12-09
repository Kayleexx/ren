use super::{
    app::{App, unfinished},
    tasks::label,
    theme::{Theme, fit},
    view::status,
};
use crate::tui::avatar::Mood;
use protocol::{AgentView, RunView};
use ratatui::text::{Line, Span};
use std::collections::{HashMap, HashSet};

const HELPERS_SHOWN: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Rank {
    Asking,
    Working,
    Chosen,
    Recent,
    Rest,
}

pub(super) fn lines(app: &App, theme: &Theme, width: usize, rows: usize) -> Vec<Line<'static>> {
    if app.agents.len() < 2 || rows < 3 {
        return Vec::new();
    }
    let g = theme.glyphs;
    let asking: HashSet<&str> = app
        .attention
        .approvals()
        .iter()
        .map(|a| a.agent.as_str())
        .collect();
    let mut running: HashMap<&str, &RunView> = HashMap::new();
    let mut helpers: HashMap<_, Vec<&RunView>> = HashMap::new();
    for run in app.runs.iter().filter(|r| unfinished(r.status)) {
        match run.parent {
            Some(parent) => helpers.entry(parent).or_default().push(run),
            None => {
                running.insert(run.agent.as_str(), run);
            }
        }
    }
    let mut ranked: Vec<(Rank, &AgentView)> = app
        .agents
        .iter()
        .map(|agent| {
            let rank = if asking.contains(agent.name.as_str()) {
                Rank::Asking
            } else if running.contains_key(agent.name.as_str()) {
                Rank::Working
            } else if agent.name == app.selected {
                Rank::Chosen
            } else if matches!(app.mood(agent), Mood::Done | Mood::Failed) {
                Rank::Recent
            } else {
                Rank::Rest
            };
            (rank, agent)
        })
        .collect();
    ranked.sort_by_key(|(rank, _)| *rank);

    let mut out = vec![Line::styled("AGENTS", theme.muted)];
    let room = width.saturating_sub(4);
    let mut shown = 0;
    for (rank, agent) in &ranked {
        let used = 1 + running
            .get(agent.name.as_str())
            .and_then(|run| helpers.get(&run.id))
            .map_or(0, |h| {
                h.len().min(HELPERS_SHOWN) + usize::from(h.len() > HELPERS_SHOWN)
            });
        if out.len() + used > rows.saturating_sub(1) && shown > 0 {
            break;
        }
        shown += 1;
        let (state, style) = status(app, theme, agent);
        let (mark, mark_style) = match (rank, app.mood(agent)) {
            (Rank::Asking, _) => (g.alert, theme.attention),
            (Rank::Working, _) => (g.online, theme.accent),
            (_, Mood::Failed) => (g.failed, theme.error),
            (_, Mood::Done) => (g.done, theme.accent),
            _ => (g.offline, theme.muted),
        };
        let chosen = agent.name == app.selected;
        let name = format!("@{}", agent.name);
        let state_width = state.chars().count();
        let name_room = room.saturating_sub(state_width + 1).max(4);
        let name_style = if chosen { theme.accent } else { theme.strong };
        let mut spans = vec![
            Span::styled(format!("{mark} "), mark_style),
            Span::styled(fit(&name, name_room, g.ellipsis), name_style),
        ];
        let pad = room.saturating_sub(spans[1].width() + state_width);
        spans.push(Span::raw(" ".repeat(pad.max(1))));
        spans.push(Span::styled(state, style));
        out.push(Line::from(spans));
        let Some(children) = running
            .get(agent.name.as_str())
            .and_then(|run| helpers.get(&run.id))
        else {
            continue;
        };
        for child in children.iter().take(HELPERS_SHOWN) {
            let text = format!("{} @{} {}", g.branch, child.agent, label(child.status));
            out.push(Line::styled(
                format!("  {}", fit(&text, room, g.ellipsis)),
                theme.muted,
            ));
        }
        if children.len() > HELPERS_SHOWN {
            let more = format!("  {} {} more", g.ellipsis, children.len() - HELPERS_SHOWN);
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
