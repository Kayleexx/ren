use super::{
    app::{App, Click, elapsed, unfinished},
    attention, avatar, kit,
    memory::ago,
    permissions,
    tasks::{self, label},
    theme::{Background, Theme, ends, fit, window, wrap},
    view::{model_name, status},
};
use protocol::{AgentView, MemoryKind, Permission};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

const CARD: u16 = 26;
const GAP: u16 = 2;
const CARD_ROWS: u16 = 10;
const CARDS_UP_TO: usize = 12;
const TWO_COLUMNS: u16 = 88;
const DETAIL: u16 = 124;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    if area.height == 0 {
        return;
    }
    let cards = app.prefs.mascot
        && theme.unicode
        && area.width >= TWO_COLUMNS
        && area.height >= 26
        && app.agents.len() <= CARDS_UP_TO;
    let width = area.width.min(CARDS_UP_TO as u16 * (CARD + GAP));
    let area = Rect::new(
        area.x + 1.min(area.width),
        area.y,
        width.saturating_sub(2),
        area.height,
    );
    frame.render_widget(
        Paragraph::new(summary(app, theme, area.width)),
        Rect::new(area.x, area.y, area.width, 1),
    );
    if app.exploring && area.height > 1 {
        let note = fit(
            "main is created when you choose a model.",
            usize::from(area.width),
            theme.glyphs.ellipsis,
        );
        frame.render_widget(
            Paragraph::new(Line::styled(note, theme.attention)),
            Rect::new(area.x, area.y + 1, area.width, 1),
        );
    }
    let skip = 2.min(area.height);
    let below = Rect::new(area.x, area.y + skip, area.width, area.height - skip);
    let used = if cards {
        draw_cards(app, theme, frame, below)
    } else {
        draw_list(app, theme, frame, below)
    };
    let used = used.min(below.height);
    let rest = Rect::new(below.x, below.y + used, below.width, below.height - used);
    if let Some(agent) = app.agents.get(app.team_index) {
        draw_agent(app, theme, frame, rest, agent, !cards);
    }
}

fn summary(app: &App, theme: &Theme, width: u16) -> Line<'static> {
    let g = theme.glyphs;
    let asking = app.attention.approvals();
    let mut working = 0;
    let mut needy = 0;
    for agent in &app.agents {
        if asking.iter().any(|a| a.agent == agent.name) {
            needy += 1;
        } else if app.current_run(&agent.name).is_some() {
            working += 1;
        }
    }
    let idle = app.agents.len() - working - needy;
    let mut left = vec![Span::styled("YOUR TEAM", theme.muted)];
    if working > 0 {
        let text = format!("   {} {working} working", app.spin(theme, 0));
        left.push(Span::styled(text, theme.accent));
    }
    if needy > 0 {
        let text = format!("   {} {needy} need you", g.alert);
        left.push(Span::styled(text, theme.attention));
    }
    left.push(Span::styled(
        format!("   {} {idle} free", g.offline),
        theme.muted,
    ));
    ends(left, vec![Span::styled("+ new agent", theme.muted)], width)
}

fn doing(app: &App, theme: &Theme, agent: &AgentView, offset: usize) -> (String, Style) {
    let g = theme.glyphs;
    if app
        .attention
        .approvals()
        .iter()
        .any(|a| a.agent == agent.name)
    {
        return (format!("{} needs you", g.alert), theme.attention);
    }
    if let Some(run) = app.current_run(&agent.name) {
        let (symbol, tone) = super::sidebar::helper_mark(app, theme, run, offset);
        return (format!("{symbol} {}", run.input), tone);
    }
    let (state, style) = status(app, theme, agent);
    (format!("{} {state}", g.offline), style)
}

fn portrait(app: &App, theme: &Theme, agent: &AgentView, chosen: bool) -> Vec<Line<'static>> {
    let mood = app.mood(agent);
    theme.portrait(
        agent.avatar,
        mood,
        app.avatar_clock(mood),
        app.mood_began(&agent.name),
        app.greeted.filter(|_| chosen),
        false,
    )
}

fn draw_cards(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) -> u16 {
    let per_row = usize::from((area.width + GAP) / (CARD + GAP)).max(1);
    let total = app.agents.len() + 1;
    let page = app.team_index / per_row * per_row;
    let shown = page..total.min(page + per_row);
    for (slot, index) in shown.clone().enumerate() {
        let x = area.x + slot as u16 * (CARD + GAP);
        let rect = Rect::new(x, area.y, CARD, CARD_ROWS).intersection(area);
        theme.target(rect, Click::Row(index));
        let chosen = index == app.team_index;
        let fill = if chosen { theme.selected } else { Style::new() };
        frame.render_widget(Block::new().style(fill), rect);
        let inner = theme.panel(frame, rect, fill);
        match app.agents.get(index) {
            Some(agent) => {
                let art = (avatar::SMALL_WIDTH as u16).min(inner.width);
                let pad = " ".repeat(usize::from((inner.width - art) / 2));
                let mut lines: Vec<Line<'static>> = portrait(app, theme, agent, chosen)
                    .into_iter()
                    .map(|mut line| {
                        line.spans.insert(0, Span::raw(pad.clone()));
                        line
                    })
                    .collect();
                let room = usize::from(inner.width);
                let name = if chosen { theme.accent } else { theme.strong };
                lines.push(Line::styled(
                    fit(agent.name.as_str(), room, theme.glyphs.ellipsis),
                    name,
                ));
                lines.push(Line::styled(
                    fit(&agent.purpose, room, theme.glyphs.ellipsis),
                    theme.muted,
                ));
                let (state, style) = doing(app, theme, agent, index);
                lines.push(Line::styled(
                    fit(&state, room, theme.glyphs.ellipsis),
                    style,
                ));
                frame.render_widget(Paragraph::new(lines).style(fill), inner);
                if chosen {
                    theme.seat(inner, area);
                }
            }
            None => {
                let style = if chosen { theme.accent } else { theme.muted };
                let middle = Rect::new(inner.x, inner.y + 3, inner.width, 1).intersection(inner);
                frame.render_widget(
                    Paragraph::new(Line::styled("+ new agent", style))
                        .centered()
                        .style(fill),
                    middle,
                );
            }
        }
        if chosen && rect.height == CARD_ROWS && rect.width == CARD {
            let heavy = format!("╰{}╯", "━".repeat(usize::from(CARD - 2)));
            frame.render_widget(
                Paragraph::new(Line::styled(heavy, theme.accent.bg_of(fill))),
                Rect::new(rect.x, rect.bottom() - 1, rect.width, 1),
            );
        }
    }
    let mut used = CARD_ROWS;
    if shown.len() < total {
        let left = if shown.start > 0 { "‹ " } else { "" };
        let right = if shown.end < total { " ›" } else { "" };
        let count = app.agents.len();
        let text = format!(
            "{left}{}-{} of {count}{right}",
            shown.start + 1,
            shown.end.min(count)
        );
        let row = Rect::new(area.x, area.y + used, area.width, 1).intersection(area);
        frame.render_widget(
            Paragraph::new(Line::styled(text, theme.muted)).right_aligned(),
            row,
        );
    }
    used += 1;
    used + 1
}

fn draw_list(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) -> u16 {
    let g = theme.glyphs;
    let width = usize::from(area.width.min(90));
    let total = app.agents.len() + 1;
    let room = usize::from(area.height / 3)
        .max(3)
        .min(usize::from(area.height));
    let mut lines = Vec::new();
    for index in window(app.team_index, total, room.saturating_sub(1).max(1)) {
        theme.target(
            Rect::new(area.x, area.y + lines.len() as u16, width as u16, 1).intersection(area),
            Click::Row(index),
        );
        let chosen = index == app.team_index;
        let Some(agent) = app.agents.get(index) else {
            let style = if chosen { theme.accent } else { theme.muted };
            lines.push(kit::row(
                theme,
                chosen,
                vec![Span::styled("+ new agent", style)],
                width,
            ));
            continue;
        };
        let mut spans = Vec::new();
        if let Some(face) = app.face(theme, &agent.name) {
            spans.extend([face, Span::raw("  ")]);
        }
        let style = if chosen { theme.accent } else { theme.strong };
        let name = fit(agent.name.as_str(), 14, g.ellipsis);
        spans.push(Span::styled(format!("{name:<15}"), style));
        let (state, tone) = doing(app, theme, agent, index);
        spans.push(Span::styled(state, tone));
        lines.push(kit::row(theme, chosen, spans, width));
    }
    let used = lines.len() as u16;
    frame.render_widget(Paragraph::new(lines), area);
    let rule = Rect::new(area.x, area.y + used, width as u16, 1).intersection(area);
    frame.render_widget(Paragraph::new(theme.rule(width as u16)), rule);
    used + 1
}

fn draw_agent(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    agent: &AgentView,
    pictured: bool,
) {
    let g = theme.glyphs;
    let width = usize::from(area.width);
    let pictured = pictured && app.prefs.mascot && area.height >= 14 && width >= 44;
    let mut head = vec![Line::from(vec![
        Span::styled(format!("@{}", agent.name), theme.accent),
        Span::raw("  "),
        Span::styled(
            fit(
                &agent.purpose,
                width.saturating_sub(agent.name.as_str().len() + 3),
                g.ellipsis,
            ),
            theme.muted,
        ),
    ])];
    let beside = if pictured {
        width.saturating_sub(avatar::SMALL_WIDTH + 3)
    } else {
        width
    };
    if let Some(workspace) = &app.workspace {
        let settings = app.model_of(&agent.name).unwrap_or(&workspace.model);
        let model = if app.model_details {
            settings.describe()
        } else {
            model_name(settings)
        };
        let place = if settings.is_local() {
            "runs on this machine"
        } else {
            "hosted"
        };
        for (row, part) in wrap(&model, beside.saturating_sub(6))
            .into_iter()
            .enumerate()
        {
            let name = if row == 0 { "model " } else { "      " };
            head.push(Line::from(vec![
                Span::styled(name, theme.muted),
                Span::raw(part),
            ]));
        }
        head.push(Line::styled(place, theme.muted));
    }
    if pictured {
        let (state, style) = status(app, theme, agent);
        head.push(Line::styled(state, style));
        let mut art = portrait(app, theme, agent, true);
        let mut words = head.into_iter();
        for line in &mut art {
            let used = line.width();
            if let Some(text) = words.next() {
                line.spans.push(Span::raw(
                    " ".repeat((avatar::SMALL_WIDTH + 3).saturating_sub(used)),
                ));
                line.spans.extend(
                    text.spans
                        .into_iter()
                        .map(|s| Span::styled(s.content, text.style.patch(s.style))),
                );
            }
        }
        art.extend(words);
        head = art;
        theme.seat(
            Rect::new(
                area.x,
                area.y,
                avatar::SMALL_WIDTH as u16,
                avatar::SMALL_ROWS as u16,
            )
            .intersection(area),
            area,
        );
    }
    let used = (head.len() as u16 + 1).min(area.height);
    frame.render_widget(Paragraph::new(head), area);
    let below = Rect::new(
        area.x,
        area.y + used,
        area.width.min(DETAIL),
        area.height - used,
    );
    if below.width >= TWO_COLUMNS {
        let left = below.width.saturating_sub(44);
        let work = work(app, theme, agent, usize::from(left - 3));
        frame.render_widget(
            Paragraph::new(work),
            Rect::new(below.x, below.y, left - 3, below.height),
        );
        let mut side = access(app, theme, agent, 44);
        side.extend(remembers(app, theme, agent));
        frame.render_widget(
            Paragraph::new(side),
            Rect::new(below.x + left, below.y, 44, below.height),
        );
    } else {
        let mut lines = Vec::new();
        let busy = app.current_run(&agent.name).is_some();
        let may = access(app, theme, agent, usize::from(below.width));
        let done = work(app, theme, agent, usize::from(below.width));
        let mut notes = remembers(app, theme, agent);
        notes.push(Line::default());
        if busy {
            lines.extend(done);
            lines.extend(may);
            lines.extend(notes);
        } else {
            lines.extend(may);
            lines.extend(notes);
            lines.extend(done);
        }
        let last = usize::from(below.height).saturating_sub(1);
        if lines.get(last).is_some_and(|l| l.to_string() == "RECENT") {
            lines.truncate(last);
        }
        frame.render_widget(Paragraph::new(lines), below);
    }
}

fn work(app: &App, theme: &Theme, agent: &AgentView, width: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = Vec::new();
    if let Some(run) = app.current_run(&agent.name) {
        lines.push(kit::section(theme, "NOW"));
        let (symbol, tone) = tasks::state_mark(app, theme, run);
        lines.push(Line::from(vec![
            Span::styled(format!("{symbol} "), tone),
            Span::raw(fit(&run.input, width.saturating_sub(2), g.ellipsis)),
        ]));
        lines.extend(attention::tree(app, theme, run.id, width));
        lines.push(Line::default());
    }
    let recent: Vec<Line<'static>> = app
        .runs
        .iter()
        .filter(|r| r.agent == agent.name && !unfinished(r.status))
        .take(5)
        .map(|run| {
            let (symbol, tone) = tasks::state_mark(app, theme, run);
            let when = format!(
                "{} {} {}",
                label(run.status),
                g.sep,
                ago(elapsed(run.created_at))
            );
            let room = width.saturating_sub(when.chars().count() + 4);
            ends(
                vec![
                    Span::styled(format!("{symbol} "), tone),
                    Span::raw(fit(&run.input, room, g.ellipsis)),
                ],
                vec![Span::styled(when, theme.muted)],
                width as u16,
            )
        })
        .collect();
    if !recent.is_empty() {
        lines.push(kit::section(theme, "RECENT"));
        lines.extend(recent);
        lines.push(Line::default());
    }
    if lines.is_empty() {
        lines.push(Line::styled("No tasks yet. Enter starts one.", theme.muted));
        lines.push(Line::default());
    }
    lines
}

fn access(app: &App, theme: &Theme, agent: &AgentView, width: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = vec![kit::section(theme, "CAN")];
    let rules = app
        .profile
        .as_ref()
        .filter(|(shown, _)| *shown == agent.name)
        .and_then(|(_, rules)| rules.as_ref());
    let Some(rules) = rules else {
        lines.push(Line::styled("asking the daemon", theme.muted));
        lines.push(Line::default());
        return lines;
    };
    let mut used = 0;
    let mut row: Vec<Span<'static>> = Vec::new();
    let mut ordered: Vec<_> = rules.iter().collect();
    ordered.sort_by_key(|rule| match rule.permission {
        Permission::Allow => 0,
        Permission::Ask => 1,
        Permission::Deny => 2,
    });
    for rule in ordered {
        let name = permissions::explained(&rule.tool).0.to_lowercase();
        let (mark, note, style) = match rule.permission {
            Permission::Allow => (g.done, "", theme.accent),
            Permission::Ask => (g.alert, " (asks first)", theme.attention),
            Permission::Deny => (g.failed, " (denied)", theme.error),
        };
        let cell = format!("{mark} {name}{note}");
        let size = Span::raw(cell.as_str()).width().div_ceil(21) * 21;
        if used + size > width.max(21) && !row.is_empty() {
            lines.push(Line::from(std::mem::take(&mut row)));
            used = 0;
        }
        let pad = size - Span::raw(cell.as_str()).width();
        row.push(Span::styled(format!("{mark} "), style));
        row.push(Span::raw(format!("{name}{note}{}", " ".repeat(pad))));
        used += size;
    }
    if !row.is_empty() {
        lines.push(Line::from(row));
    }
    lines.push(Line::default());
    lines
}

fn remembers(app: &App, theme: &Theme, agent: &AgentView) -> Vec<Line<'static>> {
    let Some((counts, more)) = app.memory.held(&agent.name) else {
        return Vec::new();
    };
    let more = if more { "+" } else { "" };
    let spans = [
        (MemoryKind::Fact, "fact"),
        (MemoryKind::Method, "method"),
        (MemoryKind::Experience, "experience"),
    ]
    .into_iter()
    .zip(counts)
    .flat_map(|((kind, name), count)| {
        let (glyph, style) = kit::kind(theme, kind);
        let plural = if count == 1 { "" } else { "s" };
        [
            Span::styled(format!("{glyph} "), style),
            Span::raw(format!("{count}{more} {name}{plural}   ")),
        ]
    });
    vec![
        kit::section(theme, "REMEMBERS (private)"),
        Line::from(spans.collect::<Vec<_>>()),
    ]
}
