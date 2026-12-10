use super::{
    app::{App, Effect},
    theme::{Theme, fit, window},
};
use protocol::AgentName;
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph},
};

const VISIBLE: usize = 7;
const WIDTH: u16 = 62;
const MENU: [(&str, &str); 3] = [
    ("Mention in this message", "just a name in your text"),
    ("Ask for help", "it works on it, the answer returns here"),
    ("Open its conversation", "your draft stays here"),
];

#[derive(Debug, Default)]
pub(super) struct Suggest {
    pub index: usize,
    pub files: Vec<String>,
    pub asked: Option<String>,
    pub menu: Option<(AgentName, usize)>,
    pub asking: bool,
    dismissed: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Trigger {
    Mention { start: usize, query: String },
    Command { query: String },
}

impl Trigger {
    fn start(&self) -> usize {
        match self {
            Self::Mention { start, .. } => *start,
            Self::Command { .. } => 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Choice {
    Agent(AgentName, String),
    File(String),
    Command(&'static str, &'static str),
}

impl App {
    pub(super) fn trigger(&self) -> Option<Trigger> {
        let before = self.composer.get(..self.composer.cursor())?;
        let found = if self.composer.command && !before.contains(char::is_whitespace) {
            Trigger::Command {
                query: before.strip_prefix('/')?.to_owned(),
            }
        } else {
            let start = before
                .char_indices()
                .rev()
                .find(|(_, c)| c.is_whitespace())
                .map_or(0, |(i, c)| i + c.len_utf8());
            Trigger::Mention {
                start,
                query: before[start..].strip_prefix('@')?.to_owned(),
            }
        };
        (self.suggest.dismissed != Some(found.start())).then_some(found)
    }

    pub(super) fn choices(&self) -> Vec<Choice> {
        match self.trigger() {
            None => Vec::new(),
            Some(Trigger::Command { query }) => self
                .actions(&query)
                .into_iter()
                .map(|(name, about)| Choice::Command(name, about))
                .collect(),
            Some(Trigger::Mention { query, .. }) => {
                let name = query.split('#').next().unwrap_or_default();
                let mut agents = self.picker_matches(name);
                if self.suggest.asking {
                    agents.retain(|a| a.name != self.selected);
                }
                let wanted = name.to_ascii_lowercase();
                agents.sort_by_key(|a| {
                    (
                        a.name.as_str() != wanted,
                        !a.name.as_str().starts_with(&wanted),
                        a.name == self.selected,
                    )
                });
                let agents = agents
                    .into_iter()
                    .map(|a| Choice::Agent(a.name.clone(), a.purpose.to_string()));
                let files = self
                    .suggest
                    .files
                    .iter()
                    .filter(|_| !self.suggest.asking)
                    .map(|path| Choice::File(path.clone()));
                agents.chain(files).collect()
            }
        }
    }

    pub(super) fn dismiss_suggestions(&mut self) {
        self.suggest.dismissed = self.trigger().map(|t| t.start());
        self.suggest.menu = None;
        self.suggest.asking = false;
    }

    pub(super) fn typed(&mut self) {
        self.focus = None;
        self.suggest.index = 0;
        self.suggest.menu = None;
        let gone = self
            .suggest
            .dismissed
            .is_some_and(|start| self.composer.len() <= start);
        if gone || self.composer.is_empty() {
            self.suggest.dismissed = None;
            self.suggest.asking = false;
        }
    }

    pub(super) fn suggest_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
        {
            return None;
        }
        if let Some((agent, at)) = self.suggest.menu.clone() {
            match key.code {
                KeyCode::Up => self.suggest.menu = Some((agent, at.saturating_sub(1))),
                KeyCode::Down => {
                    self.suggest.menu = Some((agent, (at + 1).min(MENU.len() - 1)));
                }
                KeyCode::Enter | KeyCode::Tab => return Some(self.use_agent(agent, at)),
                KeyCode::Esc | KeyCode::Left => self.suggest.menu = None,
                _ => return None,
            }
            return Some(Vec::new());
        }
        let choices = self.choices();
        if choices.is_empty() {
            return None;
        }
        let at = self.suggest.index.min(choices.len() - 1);
        match key.code {
            KeyCode::Up => self.suggest.index = at.checked_sub(1).unwrap_or(choices.len() - 1),
            KeyCode::Down => self.suggest.index = (at + 1) % choices.len(),
            KeyCode::Esc => self.dismiss_suggestions(),
            KeyCode::Right if self.composer.cursor() == self.composer.len() => {
                let Choice::Agent(agent, _) = &choices[at] else {
                    return None;
                };
                self.suggest.menu = Some((agent.clone(), 1));
            }
            KeyCode::Tab => return Some(self.accept(choices[at].clone(), false)),
            KeyCode::Enter => return Some(self.accept(choices[at].clone(), true)),
            _ => return None,
        }
        Some(Vec::new())
    }

    fn accept(&mut self, choice: Choice, enter: bool) -> Vec<Effect> {
        match choice {
            Choice::Command(name, _) => {
                self.composer.clear();
                self.typed();
                self.act(name, "")
            }
            Choice::Agent(agent, _) => {
                let how = if self.suggest.asking {
                    1
                } else if enter && self.standalone() {
                    2
                } else {
                    0
                };
                self.use_agent(agent, how)
            }
            Choice::File(path) => {
                let range = match self.trigger() {
                    Some(Trigger::Mention { query, .. }) => query
                        .find('#')
                        .map(|at| query[at..].to_owned())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                self.complete(&format!("@{path}{range} "));
                Vec::new()
            }
        }
    }

    fn standalone(&self) -> bool {
        self.composer.cursor() == self.composer.len()
            && matches!(self.trigger(), Some(Trigger::Mention { start, .. })
                if self.composer[..start].trim().is_empty())
    }

    fn complete(&mut self, text: &str) {
        if let Some(Trigger::Mention { start, .. }) = self.trigger() {
            self.composer.replace_before_cursor(start, text);
        }
        self.typed();
    }

    fn use_agent(&mut self, agent: AgentName, how: usize) -> Vec<Effect> {
        match how {
            0 => {
                self.complete(&format!("@{agent} "));
                Vec::new()
            }
            1 => {
                self.complete("");
                self.suggest.asking = false;
                self.composer.helper = Some(agent);
                Vec::new()
            }
            _ => {
                self.complete("");
                self.switch_to(agent)
            }
        }
    }

    pub(super) fn begin_mention(&mut self, asking: bool) {
        let spaced = self
            .composer
            .get(..self.composer.cursor())
            .and_then(|before| before.chars().next_back())
            .is_none_or(char::is_whitespace);
        self.composer.insert(if spaced { "@" } else { " @" });
        self.suggest.dismissed = None;
        self.typed();
        self.suggest.asking = asking;
    }
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, above: Rect, cursor: u16) {
    if let Some((agent, at)) = &app.suggest.menu {
        let mut lines = vec![Line::from(Span::styled(format!(" @{agent}"), theme.strong))];
        for (n, (what, why)) in MENU.iter().enumerate() {
            let style = if n == *at {
                theme.selected
            } else {
                theme.surface
            };
            lines.push(Line::styled(format!(" {what}"), theme.strong.patch(style)));
            lines.push(Line::styled(format!("   {why}"), theme.muted.patch(style)));
        }
        popup(theme, frame, above, cursor, lines);
        return;
    }
    let choices = app.choices();
    if choices.is_empty() {
        return;
    }
    let at = app.suggest.index.min(choices.len() - 1);
    let width = usize::from(WIDTH.min(above.width).saturating_sub(2));
    let room = VISIBLE.min(usize::from(above.height).saturating_sub(5).max(1));
    let ellipsis = theme.glyphs.ellipsis;
    let mut lines = Vec::new();
    let mut section = "";
    for n in window(at, choices.len(), room) {
        let chosen = n == at;
        let style = if chosen {
            theme.selected
        } else {
            theme.surface
        };
        let mark = if chosen { theme.glyphs.pointer } else { " " };
        let mut spans = vec![Span::styled(format!("{mark} "), theme.accent)];
        let (title, name, about) = match &choices[n] {
            Choice::Agent(agent, purpose) => {
                if let Some(face) = app.face(theme, agent) {
                    spans.extend([face, Span::raw(" ")]);
                }
                ("agents", agent.to_string(), purpose.clone())
            }
            Choice::File(path) => {
                let (folder, file) = path.rsplit_once('/').unwrap_or(("", path));
                ("files", file.to_owned(), folder.to_owned())
            }
            Choice::Command(name, about) => ("actions", format!("/{name}"), (*about).to_owned()),
        };
        if title != section {
            section = title;
            lines.push(Line::styled(
                format!("  {}", title.to_uppercase()),
                theme.muted,
            ));
        }
        spans.push(Span::raw(format!("{name:<18} ")));
        let used: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::styled(
            fit(&about, width.saturating_sub(used), ellipsis),
            theme.muted,
        ));
        let used: usize = spans.iter().map(Span::width).sum();
        spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        lines.push(Line::from(spans).style(style));
    }
    let sep = theme.glyphs.sep;
    let hint = match &choices[at] {
        Choice::Agent(..) if app.suggest.asking => "enter ask".to_owned(),
        Choice::Agent(agent, _) if app.standalone() => {
            format!("enter switch to @{agent} {sep} tab write to them {sep} right: ask")
        }
        Choice::Agent(..) => format!("enter mention {sep} right: ask or open {sep} esc"),
        Choice::File(_) => format!("enter attach {sep} #10-40 for lines {sep} esc"),
        Choice::Command(..) => format!("enter run {sep} esc"),
    };
    let more = choices.len().saturating_sub(room);
    let hint = if more > 0 {
        format!("  {hint} {sep} {more} more")
    } else {
        format!("  {hint}")
    };
    lines.push(Line::styled(fit(&hint, width, ellipsis), theme.muted));
    popup(theme, frame, above, cursor, lines);
}

fn popup(
    theme: &Theme,
    frame: &mut Frame<'_>,
    above: Rect,
    cursor: u16,
    lines: Vec<Line<'static>>,
) {
    let width = WIDTH.min(above.width);
    let height = (lines.len() as u16 + 2).min(above.height);
    let x = cursor
        .saturating_sub(4)
        .max(above.x)
        .min(above.right().saturating_sub(width));
    let area = Rect::new(x, above.bottom() - height, width, height);
    let border = if theme.unicode {
        BorderType::Rounded
    } else {
        BorderType::Plain
    };
    let block = Block::bordered()
        .border_type(border)
        .border_style(theme.border)
        .style(theme.surface);
    frame.render_widget(Clear, area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}
