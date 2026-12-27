use super::{Key, MemoryPage, Mode, Purpose};
use crate::when;
use crossterm::event::KeyCode;
use protocol::{AgentName, ConnectionQuery, ConnectionsView};

impl MemoryPage {
    pub(in crate::tui) fn graph_focused(&self) -> bool {
        self.mode == Mode::Connections
            && (self.open.is_some()
                || self.graph_query.before.is_some()
                || self.graph_query.entity.is_some()
                || self.graph_query.alias.is_some()
                || self.typing.is_some()
                || self
                    .connections()
                    .is_some_and(|view| !view.claims.is_empty()))
    }

    pub(in crate::tui) fn graph_time_label(&self) -> String {
        if self.graph_query.periods {
            return "Now and before · the dates say when each was true".to_owned();
        }
        let zone = when::zone();
        let day = self
            .graph_query
            .valid_at
            .map(|time| format!("As of {}", when::show(time.0, &zone)));
        let record = self
            .graph_query
            .recorded_through
            .map(|sequence| format!("through record {sequence}"));
        match (day, record) {
            (None, None) => "Current information".to_owned(),
            (Some(day), None) => day,
            (None, Some(record)) => format!("What Ren knew · {record}"),
            (Some(day), Some(record)) => format!("{day} · {record}"),
        }
    }

    pub(super) fn graph_request(&self) -> Option<(AgentName, ConnectionQuery)> {
        if self.mode != Mode::Connections {
            return None;
        }
        let mut query = self.graph_query.clone();
        if query.entity.is_none() && query.alias.is_none() {
            query.memory = self.open;
        }
        Some((self.graph_reader.clone()?, query))
    }

    pub(in crate::tui) fn connections(&self) -> Option<&ConnectionsView> {
        let (sent, view) = self.loaded.as_ref()?.graph.as_ref()?;
        (self.graph_request().as_ref() == Some(sent)).then_some(view.as_ref())
    }

    pub(super) fn follow(&mut self, query: ConnectionQuery, back: bool) -> Key {
        if back {
            if self.graph_back.len() >= 16 {
                self.graph_back.remove(0);
            }
            self.graph_back
                .push((self.graph_query.clone(), self.graph_index, self.scroll));
        }
        self.graph_query = query;
        self.graph_index = 0;
        self.scroll = 0;
        self.graph_error = None;
        Key::Ask(self.ask(None))
    }

    pub(super) fn graph_shortcuts(&self) -> Vec<(char, &'static str)> {
        let past = if self.graph_query.periods {
            "hide past ones"
        } else {
            "show past ones too"
        };
        let mut found = vec![('s', "find a name"), ('t', "pick a date"), ('h', past)];
        let view = self.connections();
        if view.is_some_and(|view| view.next.is_some()) {
            found.push(('o', "older ones"));
        }
        if !self.graph_back.is_empty() {
            found.push(('b', "go back"));
        }
        if view.is_some_and(|view| view.claims.get(self.graph_index).is_some()) {
            found.extend([('q', "ask an agent about this"), ('g', "open its note")]);
        }
        found
    }

    pub(super) fn graph_key(&mut self, code: KeyCode) -> Option<Key> {
        match code {
            KeyCode::Char('s' | '/') => {
                self.names = None;
                self.typing = Some((Purpose::Entity, String::new()));
            }
            KeyCode::Char('t') => self.typing = Some((Purpose::Time, String::new())),
            KeyCode::Char('h') => {
                let query = ConnectionQuery {
                    periods: !self.graph_query.periods,
                    before: None,
                    ..self.graph_query.clone()
                };
                return Some(self.follow(query, true));
            }
            KeyCode::Char('o') => {
                let query = ConnectionQuery {
                    before: Some(self.connections()?.next?),
                    ..self.graph_query.clone()
                };
                return Some(self.follow(query, true));
            }
            KeyCode::Char('b') | KeyCode::Esc if !self.graph_back.is_empty() => {
                let (query, index, scroll) = self.graph_back.pop()?;
                let ask = self.follow(query, false);
                self.graph_index = index;
                self.scroll = scroll;
                return Some(ask);
            }
            KeyCode::Down if self.graph_focused() && self.connections().is_some() => {
                self.graph_index =
                    (self.graph_index + 1).min(self.connections()?.claims.len().saturating_sub(1));
                self.scroll = self.graph_index.saturating_sub(2) as u16;
            }
            KeyCode::Up if self.graph_focused() && self.connections().is_some() => {
                self.graph_index = self.graph_index.saturating_sub(1);
                self.scroll = self.graph_index.saturating_sub(2) as u16;
            }
            KeyCode::Enter => {
                let claim = self.connections()?.claims.get(self.graph_index)?;
                let reverse = self.graph_query.entity.as_ref() == Some(&claim.object)
                    || self.graph_query.alias.as_ref().is_some_and(|alias| {
                        alias.eq_ignore_ascii_case(&claim.object_label)
                            && !alias.eq_ignore_ascii_case(&claim.subject_label)
                    });
                let entity = if reverse {
                    &claim.subject
                } else {
                    &claim.object
                };
                let query = ConnectionQuery {
                    memory: None,
                    entity: Some(entity.clone()),
                    alias: None,
                    private: Some(claim.private),
                    before: None,
                    ..self.graph_query
                };
                return Some(self.follow(query, true));
            }
            KeyCode::Char('q') => {
                let claim = self.connections()?.claims.get(self.graph_index)?;
                let text = format!(
                    "About “{} {} {}”: ",
                    claim.subject_label,
                    claim.predicate.replace('_', " "),
                    claim.object_label
                );
                return Some(Key::Compose(text));
            }
            KeyCode::Char('g') => {
                let id = self.connections()?.claims.get(self.graph_index)?.memory;
                self.graph_source_return = Some((self.open, self.scroll));
                self.mode = Mode::Remembered;
                self.open = Some(id);
                self.scroll = 0;
                return Some(Key::Ask(self.ask(None)));
            }
            _ => return None,
        }
        Some(Key::Done)
    }
}
