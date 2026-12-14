use super::{
    app::{App, Effect},
    attention, kit,
    theme::{Figure, Theme, ends, fit, window},
    view,
};
use protocol::{AgentView, state::RunState};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Alignment, Rect},
    text::{Line, Span},
    widgets::Paragraph,
};

const TILE: u16 = 22;
const WIDTH: u16 = 96;

impl App {
    pub(super) fn lounging(&self) -> bool {
        self.home && !self.runs.is_empty() && !self.exploring
    }

    fn chosen_tile(&self) -> usize {
        self.tile
            .unwrap_or_else(|| {
                self.agents
                    .iter()
                    .position(|a| a.name == self.selected)
                    .unwrap_or(0)
            })
            .min(self.agents.len().saturating_sub(1))
    }

    pub(super) fn lounge_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        if !self.lounging()
            || !self.composer.is_empty()
            || self.composer.helper.is_some()
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
        {
            return None;
        }
        let at = self.chosen_tile();
        match key.code {
            KeyCode::Left => self.tile = Some(at.saturating_sub(1)),
            KeyCode::Right => self.tile = Some((at + 1).min(self.agents.len().saturating_sub(1))),
            KeyCode::Enter => {
                let agent = self.agents.get(at)?.name.clone();
                let working = self.current_run(&agent).map(|r| r.id);
                let asking = self.attention.approvals().iter().any(|a| a.agent == agent);
                let mut effects = self.select(agent);
                self.home = false;
                if let Some(run) = working.filter(|_| !asking) {
                    effects.extend(self.open(run, false));
                }
                return Some(effects);
            }
            _ => return None,
        }
        Some(Vec::new())
    }
}

fn action(app: &App, agent: &AgentView) -> &'static str {
    if app
        .attention
        .approvals()
        .iter()
        .any(|a| a.agent == agent.name)
    {
        "respond"
    } else if app.current_run(&agent.name).is_some() {
        "watch"
    } else if app
        .runs
        .iter()
        .find(|r| r.agent == agent.name)
        .is_some_and(|r| r.status == RunState::Completed)
    {
        "see findings"
    } else {
        "talk"
    }
}

pub(super) fn portrait(app: &App, theme: &Theme, agent: &AgentView) -> Vec<Line<'static>> {
    let figure = if agent.name.is_main() {
        Figure::Ren(app.pet.frame(app.pet_facts()).0)
    } else {
        let mood = app.mood(agent);
        Figure::Agent {
            avatar: agent.avatar,
            mood,
            clock: app.avatar_clock(mood),
            changed: app.mood_began(&agent.name),
            greeted: None,
        }
    };
    theme.figure(figure, false)
}

fn centered(frame: &mut Frame<'_>, area: Rect, line: Line<'static>) {
    frame.render_widget(Paragraph::new(line).alignment(Alignment::Center), area);
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let width = area.width.min(WIDTH);
    let x = area.x + (area.width - width) / 2;
    let bottom = area.bottom();
    let row = |y: u16| Rect::new(x, y.min(bottom), width, u16::from(y < bottom));
    let ellipsis = theme.glyphs.ellipsis;
    let mut y = area.y + u16::from(area.height >= 20) + area.height.saturating_sub(24) / 2;

    let working = app
        .runs
        .iter()
        .filter(|r| r.parent.is_none() && super::app::unfinished(r.status))
        .count();
    let asking = app.attention.approvals().len();
    let mut facts = Vec::new();
    if working > 0 {
        facts.push(format!("{working} working"));
    }
    if asking > 0 {
        facts.push(format!("{asking} need you"));
    }
    if facts.is_empty() {
        facts.push("nothing is running".to_owned());
    }
    centered(
        frame,
        row(y),
        Line::styled(
            if app.prefs.name.is_empty() {
                "good to see you again.".to_owned()
            } else {
                format!("welcome back, {}.", app.prefs.name)
            },
            theme.strong,
        ),
    );
    let facts = app.pet.says().map_or_else(
        || facts.join(&format!(" {} ", theme.glyphs.sep)),
        str::to_owned,
    );
    centered(frame, row(y + 1), Line::styled(facts, theme.muted));
    y += 3;

    let chosen = app.chosen_tile();
    let columns = usize::from(width / TILE).max(1);
    let art = app.prefs.mascot && area.height >= 18 && width >= TILE;
    let tall = if art { 11 } else { 5 };
    let shown = window(chosen, app.agents.len(), columns);
    let across = shown.len() as u16 * TILE.min(width);
    let mut left = x + width.saturating_sub(across) / 2;
    for n in shown.clone() {
        let Some(agent) = app.agents.get(n) else {
            break;
        };
        let wide = TILE.min(width);
        let tile = Rect::new(left, y, wide, tall.min(bottom.saturating_sub(y)));
        let picked = n == chosen;
        if picked {
            frame.buffer_mut().set_style(tile, theme.selected);
        }
        let line = |offset: u16| Rect::new(left, y + offset, wide, u16::from(y + offset < bottom));
        let mut at = 0;
        if art {
            let picture = portrait(app, theme, agent);
            let across = picture.iter().map(Line::width).max().unwrap_or(0) as u16;
            let rows = picture.len() as u16;
            let place = Rect::new(
                left + wide.saturating_sub(across) / 2,
                y,
                across.min(wide),
                rows.min(bottom.saturating_sub(y)),
            );
            frame.render_widget(Paragraph::new(picture), place);
            at = 6;
        }
        let (state, style) = view::status(app, theme, agent);
        let room = usize::from(wide.saturating_sub(2));
        centered(
            frame,
            line(at),
            Line::styled(agent.name.to_string(), theme.strong),
        );
        centered(
            frame,
            line(at + 1),
            Line::styled(fit(&agent.purpose.to_string(), room, ellipsis), theme.muted),
        );
        centered(frame, line(at + 2), Line::styled(state, style));
        let label = action(app, agent);
        let (label, style) = if picked {
            (format!("enter  {label}"), theme.accent)
        } else {
            (label.to_owned(), theme.muted)
        };
        centered(frame, line(at + 3), Line::styled(label, style));
        left += wide;
    }
    y += tall + 1;
    if app.agents.len() > columns {
        let more = format!(
            "{} of {} agents {} left/right to see the rest",
            shown.len(),
            app.agents.len(),
            theme.glyphs.sep
        );
        centered(frame, row(y - 1), Line::styled(more, theme.muted));
        y += 1;
    }

    let room = usize::from(bottom.saturating_sub(y));
    if room < 2 {
        return;
    }
    let limit = (room - 1).min(5);
    let mut lines = attention::away(app, theme, usize::from(width), limit, None);
    if lines.is_empty() {
        lines.push(kit::section(theme, "RECENT"));
        let runs = app.runs.iter().filter(|r| r.parent.is_none());
        lines.extend(runs.take(limit).map(|run| {
            let (mark, style) = match run.status {
                RunState::Completed => (theme.glyphs.done, theme.accent),
                RunState::Failed | RunState::Cancelled => ("!", theme.attention),
                _ => (theme.glyphs.online, theme.accent),
            };
            let who = format!("@{}", run.agent);
            let space = usize::from(width).saturating_sub(who.len() + 4);
            ends(
                vec![
                    Span::styled(format!("{mark} "), style),
                    Span::raw(fit(&run.input, space, ellipsis)),
                ],
                vec![Span::styled(who, theme.muted)],
                width,
            )
        }));
    }
    frame.render_widget(Paragraph::new(lines), Rect::new(x, y, width, bottom - y));
}
