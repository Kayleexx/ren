use super::{
    app::{App, Click, Effect, View},
    journal,
    theme::{Figure, Theme, fit, window},
    view,
};
use protocol::{AgentView, DraftState, state::RunState};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::{Alignment, Rect},
    text::Line,
    widgets::Paragraph,
};

const TILE: u16 = 24;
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
            KeyCode::Up if self.entry.is_none() => {
                self.show(View::Team);
                return Some(Vec::new());
            }
            KeyCode::Right => self.tile = Some((at + 1).min(self.agents.len().saturating_sub(1))),
            KeyCode::Enter if self.entry.is_none() => {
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
        "answer"
    } else if app.current_run(&agent.name).is_some() {
        "watch"
    } else {
        match app.runs.iter().find(|r| r.agent == agent.name) {
            Some(run) if run.draft == Some(DraftState::Open) => "see the changes",
            Some(run) if run.status == RunState::Completed => "read the answer",
            _ => "talk",
        }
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
    theme.figure(figure)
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
    let mut y = area.y + u16::from(area.height >= 24) + area.height.saturating_sub(24) / 2;

    let working = app.busy();
    let asking = app.attention.needs();
    let mut facts = Vec::new();
    if working > 0 {
        facts.push(format!("{working} working"));
    }
    if asking > 0 {
        let verb = if asking == 1 { "needs" } else { "need" };
        facts.push(format!("{asking} {verb} you"));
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
    let journal = 11 + usize::from(app.agents.len() > columns);
    let art = app.prefs.mascot
        && usize::from(area.height) >= theme.creature_rows() + journal
        && width >= TILE;
    let above = if art { theme.creature_rows() as u16 } else { 0 };
    let tall = above + 4;
    let shown = window(chosen, app.agents.len(), columns);
    let across = shown.len() as u16 * TILE.min(width);
    let mut left = x + width.saturating_sub(across) / 2;
    for n in shown.clone() {
        let Some(agent) = app.agents.get(n) else {
            break;
        };
        let wide = TILE.min(width);
        let tile = Rect::new(left, y, wide, tall.min(bottom.saturating_sub(y)));
        let picked = n == chosen && app.entry.is_none();
        theme.target(tile, Click::Tile(n));
        if picked {
            frame.buffer_mut().set_style(tile, theme.selected);
        }
        let line = |offset: u16| Rect::new(left, y + offset, wide, u16::from(y + offset < bottom));
        let at = above;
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
        let (label, style) = if picked && app.composer.is_empty() {
            (format!("enter  {label}"), theme.accent)
        } else {
            (label.to_owned(), theme.muted)
        };
        centered(frame, line(at + 3), Line::styled(label, style));
        theme.target(line(at + 3), Click::Open(n));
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

    let room = bottom.saturating_sub(y);
    if room < 3 {
        return;
    }
    let heading = if app.attention.items().is_empty() {
        "today"
    } else {
        "while you were away"
    };
    frame.render_widget(
        Paragraph::new(Line::styled(heading, theme.muted)),
        Rect::new(x, y, width, 1),
    );
    let team = format!("all agents {} up", theme.glyphs.sep);
    let team_width = team.chars().count() as u16;
    if width > team_width + 12 {
        let spot = Rect::new(x + width - team_width, y, team_width, 1);
        frame.render_widget(Paragraph::new(Line::styled(team, theme.muted)), spot);
        theme.target(spot, Click::View(View::Team));
    }
    journal::draw(app, theme, frame, Rect::new(x, y + 1, width, room - 1));
}
