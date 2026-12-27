use super::{
    app::{App, Overlay, Shortcut, View, named, shortcut},
    tasks::state,
    theme::{Theme, fit, window},
};
use crossterm::event::KeyCode;
use protocol::{AgentName, FileHit, MemoryView, RunView, SearchView, SessionView};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

const GROUPS: [&str; 7] = [
    "all", "actions", "agents", "chats", "tasks", "memory", "files",
];
pub(super) const AGENTS: usize = 2;
const PER_GROUP: usize = 5;

#[derive(Debug, Default)]
pub(super) struct Finder {
    pub input: String,
    pub index: usize,
    pub group: usize,
    pub found: SearchView,
    pub searched: String,
    pub keys: Vec<Shortcut>,
    pub beneath: Option<Box<Overlay>>,
}

#[derive(Debug)]
pub(super) enum Item {
    Action(&'static str, &'static str, Option<&'static str>),
    Key(Shortcut),
    Agent(AgentName, String),
    Session(Box<SessionView>),
    Task(Box<RunView>),
    Memory(Box<MemoryView>),
    File(FileHit),
}

impl Item {
    fn group(&self) -> usize {
        match self {
            Self::Action(..) | Self::Key(_) => 1,
            Self::Agent(..) => 2,
            Self::Session(_) => 3,
            Self::Task(_) => 4,
            Self::Memory(_) => 5,
            Self::File(_) => 6,
        }
    }
}

impl Finder {
    pub(super) fn query(&self, app: &App) -> String {
        let input = self.input.trim();
        let command = self
            .input
            .split_once(' ')
            .is_some_and(|(first, _)| app.actions(first).iter().any(|(name, _)| *name == first));
        if command || self.over_setup() || input.chars().count() < 2 {
            String::new()
        } else {
            input.to_owned()
        }
    }

    fn over_setup(&self) -> bool {
        matches!(self.beneath.as_deref(), Some(Overlay::Setup(_)))
    }

    fn matching_keys(&self) -> impl Iterator<Item = Item> {
        let wanted = self.input.trim().to_lowercase();
        self.keys
            .iter()
            .filter(move |(code, does)| {
                does.to_lowercase().contains(&wanted) || named(*code) == wanted
            })
            .cloned()
            .map(Item::Key)
    }

    pub(super) fn takes(&self, app: &App, letters: &[char]) -> bool {
        let items = self.items(app);
        let chosen = items.get(self.index);
        matches!(chosen, Some(Item::Key((KeyCode::Char(c), _))) if letters.contains(c))
    }

    pub(super) fn next_group(&mut self) {
        self.group = (self.group + 1) % GROUPS.len();
        self.index = 0;
    }

    pub(super) fn items(&self, app: &App) -> Vec<Item> {
        if self.group == AGENTS {
            return app
                .picker_matches(self.input.trim())
                .into_iter()
                .map(|a| Item::Agent(a.name.clone(), a.purpose.to_string()))
                .collect();
        }
        if self.over_setup() {
            return self.matching_keys().collect();
        }
        let mut items: Vec<Item> = app
            .actions(&self.input)
            .into_iter()
            .map(|(name, about)| Item::Action(name, about, None))
            .collect();
        let home = self.beneath.is_none() && app.view == View::Work;
        let at = if home { items.len() } else { 0 };
        items.splice(at..at, self.matching_keys());
        if !self.input.trim().is_empty() {
            items.extend(
                app.unavailable(&self.input)
                    .into_iter()
                    .map(|(name, about, why)| Item::Action(name, about, Some(why))),
            );
        }
        let query = self.query(app);
        if !query.is_empty() {
            items.extend(
                app.picker_matches(&query)
                    .into_iter()
                    .map(|a| Item::Agent(a.name.clone(), a.purpose.clone())),
            );
        }
        if !query.is_empty() && query == self.searched {
            let found = &self.found;
            items.extend(
                found
                    .sessions
                    .iter()
                    .map(|s| Item::Session(Box::new(s.clone()))),
            );
            items.extend(found.tasks.iter().map(|r| Item::Task(Box::new(r.clone()))));
            items.extend(
                found
                    .memories
                    .iter()
                    .map(|m| Item::Memory(Box::new(m.clone()))),
            );
            items.extend(found.files.iter().cloned().map(Item::File));
        }
        let mut shown = [0; GROUPS.len()];
        let mixed = self.group == 0 && !query.is_empty();
        items.retain(|item| {
            let group = item.group();
            if matches!(item, Item::Key(_)) {
                return self.group == 0 || self.group == group;
            }
            shown[group] += 1;
            (self.group == 0 || self.group == group) && (!mixed || shown[group] <= PER_GROUP)
        });
        items
    }

    pub(super) fn lines(
        &self,
        app: &App,
        theme: &Theme,
        width: usize,
        room: usize,
    ) -> Vec<Line<'static>> {
        let g = theme.glyphs;
        let items = self.items(app);
        let typed = if self.input.is_empty() {
            Span::styled("type an action, or anything you want to find", theme.muted)
        } else {
            Span::raw(self.input.clone())
        };
        let mut lines = vec![Line::from(vec![
            Span::styled(
                match self.group {
                    0 => "find  /".to_owned(),
                    group => format!("{}  /", GROUPS[group]),
                },
                theme.accent,
            ),
            typed,
        ])];
        if items.is_empty() {
            let none = format!("nothing matches {} tab changes what is searched", g.sep);
            lines.push(Line::styled(fit(&none, width, g.ellipsis), theme.muted));
        }
        for position in window(self.index, items.len(), room.max(1)) {
            let (text, tail, dim) = match &items[position] {
                Item::Action(name, about, why) => (
                    format!("/{name:<13}{about}"),
                    why.unwrap_or_else(|| shortcut(name)).to_owned(),
                    why.is_some(),
                ),
                Item::Key((code, does)) => (does.clone(), named(*code), false),
                Item::Agent(name, purpose) => {
                    (format!("@{name:<13}{purpose}"), "agent".to_owned(), false)
                }
                Item::Session(s) => (
                    format!(
                        "{} {} {}",
                        s.title,
                        g.sep,
                        s.excerpt.as_deref().unwrap_or_default()
                    ),
                    format!("chat @{}", s.agent),
                    false,
                ),
                Item::Task(r) => (
                    r.input.clone(),
                    format!("task @{} {}", r.agent, state(r)),
                    false,
                ),
                Item::Memory(m) => (m.content.clone(), "memory".to_owned(), false),
                Item::File(f) => match f.line {
                    Some(line) => (
                        format!("{}:{line}  {}", f.path, f.excerpt),
                        "in file".to_owned(),
                        false,
                    ),
                    None => (f.path.clone(), "file".to_owned(), false),
                },
            };
            let chosen = position == self.index;
            let mark = if chosen { g.pointer } else { " " };
            let face = match &items[position] {
                Item::Agent(name, _) => app.face(theme, name),
                _ => None,
            };
            let taken = face.as_ref().map_or(0, |face| face.width() + 1);
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let left = width.saturating_sub(Span::raw(tail.as_str()).width() + 3 + taken);
            let text = fit(&text, left, g.ellipsis);
            let pad = " ".repeat(left.saturating_sub(Span::raw(text.as_str()).width()));
            let style = match (chosen, dim) {
                (true, _) => theme.accent.patch(theme.selected),
                (false, true) => theme.muted,
                (false, false) => Style::new(),
            };
            let mut spans = vec![Span::raw(format!("{mark} "))];
            if let Some(face) = face {
                spans.extend([face, Span::raw(" ")]);
            }
            spans.push(Span::raw(fit(
                &format!("{text}{pad} {tail}"),
                width,
                g.ellipsis,
            )));
            lines.push(Line::from(spans).style(style));
        }
        lines
    }
}
