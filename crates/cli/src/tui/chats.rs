use super::{
    app::elapsed,
    theme::{Theme, fit, window},
};
use crossterm::event::{KeyCode, KeyModifiers};
use protocol::{SessionChange, SessionId, SessionView};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

#[derive(Debug, Default)]
pub(super) struct Chats {
    pub query: String,
    pub index: usize,
    pub archived: bool,
    pub list: Option<Vec<SessionView>>,
    pub renaming: Option<String>,
}

#[derive(Debug)]
pub(super) enum Act {
    Stay,
    Close,
    Load,
    New,
    Resume(Box<SessionView>),
    Change(SessionId, SessionChange),
}

impl Chats {
    fn offers_new(&self) -> bool {
        !self.archived && self.query.is_empty()
    }

    fn chosen(&self) -> Option<&SessionView> {
        let at = self.index.checked_sub(usize::from(self.offers_new()))?;
        self.list.as_ref()?.get(at)
    }

    pub(super) fn receive(&mut self, list: Vec<SessionView>) {
        let rows = list.len() + usize::from(self.offers_new());
        self.index = self.index.min(rows.saturating_sub(1));
        self.list = Some(list);
    }

    pub(super) fn key(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Act {
        let cancel = code == KeyCode::Esc
            || code == KeyCode::Char('c') && modifiers.contains(KeyModifiers::CONTROL);
        if let Some(title) = &mut self.renaming {
            match code {
                _ if cancel => self.renaming = None,
                KeyCode::Backspace => {
                    title.pop();
                }
                KeyCode::Char(c) if !modifiers.contains(KeyModifiers::CONTROL) => title.push(c),
                KeyCode::Enter => {
                    let title = std::mem::take(title);
                    self.renaming = None;
                    if let Some(id) = self.chosen().map(|s| s.id) {
                        return Act::Change(id, SessionChange::Rename { title });
                    }
                }
                _ => {}
            }
            return Act::Stay;
        }
        let count = self.list.as_ref().map_or(0, Vec::len) + usize::from(self.offers_new());
        let control = modifiers.contains(KeyModifiers::CONTROL);
        match code {
            _ if cancel => return Act::Close,
            KeyCode::Up => self.index = self.index.saturating_sub(1),
            KeyCode::Down => self.index = (self.index + 1).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                if self.offers_new() && self.index == 0 {
                    return Act::New;
                }
                if let Some(chosen) = self.chosen() {
                    return Act::Resume(Box::new(chosen.clone()));
                }
            }
            KeyCode::Tab => {
                self.archived = !self.archived;
                self.index = 0;
                return Act::Load;
            }
            KeyCode::Char('e') if control => {
                self.renaming = self.chosen().map(|s| s.title.clone());
            }
            KeyCode::Char('x') if control => {
                let archived = !self.archived;
                if let Some(id) = self.chosen().map(|s| s.id) {
                    return Act::Change(id, SessionChange::Archive { archived });
                }
            }
            KeyCode::Char('n') if control => return Act::New,
            KeyCode::Char(c) if !control => {
                self.query.push(c);
                self.index = 0;
                return Act::Load;
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.index = 0;
                return Act::Load;
            }
            _ => {}
        }
        Act::Stay
    }

    pub(super) fn lines(&self, theme: &Theme, width: usize, room: usize) -> Vec<Line<'static>> {
        let g = theme.glyphs;
        let search = if self.query.is_empty() {
            Span::styled("search titles and what was said", theme.muted)
        } else {
            Span::raw(fit(&self.query, width.saturating_sub(2), g.ellipsis))
        };
        let shelf = if self.archived {
            "ARCHIVED"
        } else {
            "CONVERSATIONS"
        };
        let mut lines = vec![
            Line::styled(shelf, theme.muted),
            Line::from(vec![
                Span::styled(format!("{} ", g.pointer), theme.accent),
                search,
            ]),
            Line::default(),
        ];
        let first = usize::from(self.offers_new());
        if self.offers_new() {
            let chosen = self.index == 0;
            let mark = if chosen { g.pointer } else { " " };
            let style = if chosen {
                theme.accent.patch(theme.selected)
            } else {
                Style::new()
            };
            lines.push(Line::styled(format!("{mark} + new conversation"), style));
        }
        let list = self.list.as_deref().unwrap_or_default();
        if list.is_empty() {
            let none = match &self.list {
                None => "loading",
                Some(_) if !self.query.is_empty() => "no conversation matches",
                Some(_) if self.archived => "nothing is archived",
                Some(_) => "no earlier conversations",
            };
            lines.push(Line::styled(none, theme.muted));
        }
        let tall = list.iter().any(|s| s.excerpt.is_some());
        let each = if tall { 2 } else { 1 };
        let rows = room.saturating_sub(5) / each;
        for position in window(self.index.saturating_sub(first), list.len(), rows.max(1)) {
            let session = &list[position];
            let chosen = position + first == self.index;
            let mark = if chosen { g.pointer } else { " " };
            let open = if session.current { g.online } else { " " };
            let tail = format!(
                "@{} {} {} task(s) {} {} ago",
                session.agent,
                g.sep,
                session.tasks,
                g.sep,
                ago(elapsed(session.updated_at))
            );
            let title = match (&self.renaming, chosen) {
                (Some(title), true) => format!("rename: {title}_"),
                _ => session.title.clone(),
            };
            let left = width.saturating_sub(Span::raw(tail.as_str()).width() + 5);
            let title = fit(&title, left, g.ellipsis);
            let pad = " ".repeat(left.saturating_sub(Span::raw(title.as_str()).width()));
            let style = if chosen {
                theme.accent.patch(theme.selected)
            } else {
                Style::new()
            };
            let line = format!("{mark} {open} {title}{pad} {tail}");
            lines.push(Line::styled(fit(&line, width, g.ellipsis), style));
            if let Some(excerpt) = &session.excerpt {
                let excerpt = format!("    {excerpt}");
                lines.push(Line::styled(fit(&excerpt, width, g.ellipsis), theme.muted));
            }
        }
        lines.push(Line::default());
        let keys = if self.renaming.is_some() {
            format!("enter save {} esc cancel", g.sep)
        } else {
            let archive = if self.archived { "restore" } else { "archive" };
            let sep = g.sep;
            format!(
                "enter open {sep} ctrl+n new {sep} ctrl+e rename {sep} ctrl+x {archive} {sep} \
                 tab shelf"
            )
        };
        lines.extend(
            super::theme::wrap(&keys, width)
                .into_iter()
                .map(|line| Line::styled(line, theme.muted)),
        );
        lines
    }
}

pub(super) fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "a moment".to_owned(),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h", seconds / 3600),
        _ => format!("{}d", seconds / 86_400),
    }
}
