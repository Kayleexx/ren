//! The Memory view: what is remembered, where it came from and how it changed. Every change is
//! asked of the daemon and shown only once it has answered.

use crate::{client::ClientError, when};
use crossterm::event::KeyCode;
use protocol::{
    AgentName, Author, ConnectionQuery, ConnectionsView, EntitiesView, EntityMatch, LearningMode,
    LearningView, MemoryChange, MemoryDetail, MemoryDraft, MemoryEdit, MemoryId, MemoryKind,
    MemoryStatus, MemoryView, Request, Response, RunId, Timestamp, Urgency, WorkspaceId,
};
use std::cell::Cell;

mod connections;

const DAYS: [&str; 4] = ["yesterday", "1 week ago", "1 month ago", "now"];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Remembered,
    Changes,
    Connections,
}

pub(super) const MODES: [(Mode, &str); 3] = [
    (Mode::Remembered, "remembered"),
    (Mode::Changes, "changes"),
    (Mode::Connections, "connections"),
];

/// What the typed line is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Purpose {
    Search,
    Add,
    Correct,
    Topics,
    Entity,
    Time,
}

#[derive(Debug)]
pub(super) struct Loaded {
    pub query: String,
    pub notes: Vec<MemoryView>,
    pub changes: Vec<MemoryChange>,
    pub learning: LearningView,
    /// The open note, if it still exists.
    pub detail: Option<Box<MemoryDetail>>,
    pub graph: Option<((AgentName, ConnectionQuery), Box<ConnectionsView>)>,
    pub left: Option<String>,
}

/// What to ask the daemon: optionally a change, then the state to show.
#[derive(Debug)]
pub(super) struct Ask {
    pub change: Option<Box<Request>>,
    pub query: String,
    pub open: Option<MemoryId>,
    pub graph: Option<(AgentName, ConnectionQuery)>,
}

#[derive(Debug, Default)]
pub(super) struct MemoryPage {
    pub mode: Mode,
    pub query: String,
    pub typing: Option<(Purpose, String)>,
    pub names: Option<(String, EntitiesView)>,
    pub pick: usize,
    seeking: bool,
    /// Asked to forget; only Enter goes through with it.
    pub confirming: bool,
    pub held: Option<(WorkspaceId, MemoryId, bool)>,
    pub open: Option<MemoryId>,
    pub loaded: Option<Box<Loaded>>,
    /// Something may have changed since it was loaded.
    pub stale: bool,
    pub index: usize,
    pub scroll: u16,
    pub kind: usize,
    pub owner: Option<Option<AgentName>>,
    pub sharing: bool,
    pub wide: Cell<bool>,
    peeked: Option<MemoryId>,
    pub graph_reader: Option<AgentName>,
    pub graph_query: ConnectionQuery,
    graph_back: Vec<(ConnectionQuery, usize, u16)>,
    pub graph_index: usize,
    pub graph_error: Option<&'static str>,
    graph_source_return: Option<(Option<MemoryId>, u16)>,
}

pub(super) const KINDS: [(&str, Option<MemoryKind>); 4] = [
    ("all", None),
    ("facts", Some(MemoryKind::Fact)),
    ("methods", Some(MemoryKind::Method)),
    ("past chats", Some(MemoryKind::Experience)),
];

pub(super) enum Key {
    /// Not a key of this view.
    Ignored,
    Done,
    Ask(Box<Ask>),
    Spend(Box<Ask>),
    Open(RunId),
    Names(AgentName, String),
    Compose(String),
}

impl MemoryPage {
    /// Nothing is read until the view is first shown.
    pub(super) fn new() -> Self {
        Self {
            stale: true,
            ..Self::default()
        }
    }

    pub(super) fn ask(&self, change: Option<Request>) -> Box<Ask> {
        Box::new(Ask {
            change: change.map(Box::new),
            query: self.query.clone(),
            open: self.open.or(self.peek()),
            graph: self.graph_request(),
        })
    }

    pub(super) fn peek(&self) -> Option<MemoryId> {
        self.wide.get().then(|| self.selected()).flatten()
    }

    pub(super) fn unpeeked(&self) -> bool {
        self.open.is_none() && self.peek().is_some_and(|id| self.peeked != Some(id))
    }

    pub(super) fn looked(&mut self) {
        self.peeked = self.open.or(self.peek());
    }

    pub(super) fn of(&mut self, agent: AgentName) {
        self.mode = Mode::Remembered;
        self.kind = 0;
        self.owner = Some(Some(agent));
        self.open = None;
        self.index = 0;
    }

    pub(super) fn held(&self, agent: &AgentName) -> Option<([usize; 3], bool)> {
        let loaded = self.loaded.as_ref().filter(|l| l.query.is_empty())?;
        let mut counts = [0; 3];
        for note in loaded
            .notes
            .iter()
            .filter(|n| n.owner.as_ref() == Some(agent))
        {
            let at = match note.kind {
                MemoryKind::Fact => 0,
                MemoryKind::Method => 1,
                MemoryKind::Experience => 2,
            };
            counts[at] += 1;
        }
        Some((counts, loaded.notes.len() >= super::memory_view::LIMIT))
    }

    pub(super) fn reveal(&mut self, memory: MemoryId) {
        self.mode = Mode::Remembered;
        self.kind = 0;
        self.owner = None;
        self.query.clear();
        self.typing = None;
        self.open = Some(memory);
        self.scroll = 0;
        self.stale = true;
    }

    pub(super) fn notes(&self) -> Vec<&MemoryView> {
        let Some(loaded) = &self.loaded else {
            return Vec::new();
        };
        loaded
            .notes
            .iter()
            .filter(|n| KINDS[self.kind].1.is_none_or(|kind| n.kind == kind))
            .filter(|n| self.owner.as_ref().is_none_or(|owner| n.owner == *owner))
            .collect()
    }

    fn next_owner(&mut self) {
        let mut owners: Vec<Option<AgentName>> = Vec::new();
        for note in self.loaded.iter().flat_map(|l| &l.notes) {
            if !owners.contains(&note.owner) {
                owners.push(note.owner.clone());
            }
        }
        let next = match &self.owner {
            None => 0,
            Some(shown) => owners
                .iter()
                .position(|o| o == shown)
                .map_or(owners.len(), |at| at + 1),
        };
        self.owner = owners.get(next).cloned();
    }

    pub(super) fn receive(&mut self, mut loaded: Box<Loaded>) {
        // A reply to an earlier search is not what is being looked for.
        if loaded.query != self.query
            || loaded.graph.as_ref().map(|(sent, _)| sent) != self.graph_request().as_ref()
        {
            return;
        }
        let wanted = self.query.to_lowercase();
        if let Some((_, graph)) = &mut loaded.graph {
            graph.claims.retain(|claim| {
                let said = format!(
                    "{} {} {}",
                    claim.subject_label,
                    claim.predicate.replace('_', " "),
                    claim.object_label
                );
                said.to_lowercase().contains(&wanted)
            });
        }
        if loaded.detail.is_none() && self.open.is_some() {
            self.open = None;
            self.confirming = false;
        }
        if let Some((_, graph)) = &loaded.graph {
            let selected = self
                .connections()
                .and_then(|view| view.claims.get(self.graph_index));
            self.graph_index = selected
                .and_then(|old| {
                    graph.claims.iter().position(|claim| {
                        (
                            claim.memory,
                            &claim.predicate,
                            &claim.subject,
                            &claim.object,
                        ) == (old.memory, &old.predicate, &old.subject, &old.object)
                    })
                })
                .unwrap_or_else(|| self.graph_index.min(graph.claims.len().saturating_sub(1)));
        }
        self.loaded = Some(loaded);
        self.index = self.index.min(self.rows().saturating_sub(1));
    }

    pub(super) fn pick(&mut self, at: usize) {
        if self.mode == Mode::Connections && self.graph_focused() {
            let last = self
                .connections()
                .map_or(0, |g| g.claims.len().saturating_sub(1));
            self.graph_index = at.min(last);
            self.scroll = self.graph_index.saturating_sub(2) as u16;
        } else {
            self.index = at.min(self.rows().saturating_sub(1));
        }
    }

    pub(super) fn go(&mut self, mode: Mode) -> Key {
        self.cancel_input();
        self.open = None;
        self.graph_source_return = None;
        self.mode = mode;
        self.index = 0;
        Key::Ask(self.ask(None))
    }

    fn rows(&self) -> usize {
        match self.mode {
            Mode::Changes => self.loaded.as_ref().map_or(0, |l| l.changes.len()),
            Mode::Remembered | Mode::Connections => self.notes().len(),
        }
    }

    fn selected(&self) -> Option<MemoryId> {
        let loaded = self.loaded.as_ref()?;
        match self.mode {
            Mode::Remembered | Mode::Connections => self.notes().get(self.index).map(|n| n.id),
            Mode::Changes => loaded
                .changes
                .get(self.index)
                .filter(|c| c.status != MemoryStatus::Forgotten)
                .map(|c| c.memory),
        }
    }

    /// The open note, once the daemon has sent it.
    fn note(&self) -> Option<&MemoryView> {
        let detail = self.loaded.as_ref()?.detail.as_ref()?;
        (Some(detail.memory.id) == self.open).then_some(&detail.memory)
    }

    fn learning_off(&self) -> bool {
        let loaded = self.loaded.as_ref();
        loaded.is_some_and(|l| l.learning.mode == LearningMode::Off)
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some((purpose, typed)) = &mut self.typing {
            if matches!(purpose, Purpose::Add | Purpose::Correct) {
                typed.push_str(text);
            } else {
                typed.push_str(&text.replace('\n', " "));
            }
        }
    }

    pub(super) fn cancel_input(&mut self) {
        self.typing = None;
        self.confirming = false;
        self.sharing = false;
    }

    pub(super) fn save_held(&mut self) -> Option<Box<Ask>> {
        let (workspace, memory, accept) = self.held.take()?;
        Some(self.ask(Some(Request::Review {
            workspace,
            memory,
            accept,
        })))
    }

    pub(super) fn key(&mut self, code: KeyCode, workspace: WorkspaceId, agent: &AgentName) -> Key {
        if code == KeyCode::Char('u') && self.held.take().is_some() {
            return Key::Done;
        }
        if self.confirming {
            self.confirming = false;
            let (KeyCode::Enter, Some(note)) = (code, self.note()) else {
                return Key::Done;
            };
            let request = Request::Forget {
                workspace,
                memory: note.id,
                expected: note.revision,
            };
            return Key::Ask(self.ask(Some(request)));
        }
        if self.sharing {
            self.sharing = false;
            let edit = MemoryEdit {
                owner: Some(None),
                ..MemoryEdit::default()
            };
            return match self.revision(workspace, edit) {
                Some(request) if code == KeyCode::Enter => Key::Ask(self.ask(Some(request))),
                _ => Key::Done,
            };
        }
        if self.typing.is_some() {
            return self.type_key(code, workspace, agent);
        }
        if self.mode == Mode::Connections
            && let Some(key) = self.graph_key(code)
        {
            return key;
        }
        if self.open.is_some() {
            return self.note_key(code, workspace, agent);
        }
        let shown = self.loaded.as_ref().and_then(|l| l.detail.as_ref());
        if let KeyCode::Char(key @ ('y' | 'n' | 'e' | 'f' | 'p' | 'u' | 't')) = code
            && self.wide.get()
            && self.mode != Mode::Connections
            && shown.is_some_and(|d| Some(d.memory.id) == self.selected())
        {
            self.open = self.selected();
            let done = self.note_key(code, workspace, agent);
            if matches!(key, 'y' | 'n') {
                self.open = None;
            }
            return done;
        }
        let step = match code {
            KeyCode::Up => {
                self.index = self.index.saturating_sub(1);
                return Key::Done;
            }
            KeyCode::Down => {
                self.index = (self.index + 1).min(self.rows().saturating_sub(1));
                return Key::Done;
            }
            KeyCode::Left => 2,
            KeyCode::Right => 1,
            KeyCode::Enter if self.mode != Mode::Connections => {
                self.open = self.selected();
                self.scroll = 0;
                return match self.open {
                    Some(_) => Key::Ask(self.ask(None)),
                    None => Key::Done,
                };
            }
            KeyCode::Char('/') => {
                self.mode = Mode::Remembered;
                self.typing = Some((Purpose::Search, self.query.clone()));
                return Key::Done;
            }
            KeyCode::Char('v') => {
                self.kind = (self.kind + 1) % KINDS.len();
                self.index = 0;
                return Key::Done;
            }
            KeyCode::Char('o') => {
                self.next_owner();
                self.index = 0;
                return Key::Done;
            }
            KeyCode::Char('a') => {
                self.typing = Some((Purpose::Add, String::new()));
                return Key::Done;
            }
            KeyCode::Char('d' | 'D') if self.learning_off() => {
                return self.key(KeyCode::Char('l'), workspace, agent);
            }
            KeyCode::Char(key @ ('d' | 'D')) => {
                let Some(loaded) = &self.loaded else {
                    return Key::Done;
                };
                let request = Request::Dream {
                    workspace,
                    deep: key == 'D' && !loaded.learning.dreaming,
                    stop: loaded.learning.dreaming,
                };
                let stopping = loaded.learning.dreaming;
                let ask = self.ask(Some(request));
                return if stopping {
                    Key::Ask(ask)
                } else {
                    Key::Spend(ask)
                };
            }
            KeyCode::Char('l') => {
                let Some(loaded) = &self.loaded else {
                    return Key::Done;
                };
                let off = loaded.learning.mode == LearningMode::Off;
                let request = Request::Learning {
                    workspace,
                    set: Some(if off {
                        LearningMode::On
                    } else {
                        LearningMode::Off
                    }),
                    limit: None,
                };
                let ask = self.ask(Some(request));
                return if off { Key::Spend(ask) } else { Key::Ask(ask) };
            }
            KeyCode::Esc if !self.query.is_empty() || self.kind != 0 || self.owner.is_some() => {
                self.query.clear();
                self.kind = 0;
                self.owner = None;
                self.index = 0;
                return Key::Ask(self.ask(None));
            }
            KeyCode::Enter => return Key::Done,
            _ => return Key::Ignored,
        };
        let at = MODES.iter().position(|(m, _)| *m == self.mode).unwrap_or(0);
        self.mode = MODES[(at + step) % MODES.len()].0;
        self.index = 0;
        Key::Ask(self.ask(None))
    }

    fn choose_name(&mut self, code: KeyCode) -> Option<Key> {
        let count = self.suggestions().len();
        match code {
            KeyCode::Up => self.pick = self.pick.saturating_sub(1),
            KeyCode::Down => self.pick = (self.pick + 1).min(count.saturating_sub(1)),
            KeyCode::Enter => {
                let found = self.suggestions().get(self.pick)?.clone();
                self.typing = None;
                let query = ConnectionQuery {
                    memory: None,
                    alias: None,
                    entity: Some(found.entity),
                    private: Some(found.private),
                    before: None,
                    ..self.graph_query
                };
                return Some(self.follow(query, true));
            }
            _ => return None,
        }
        (count > 0).then_some(Key::Done)
    }

    fn type_key(&mut self, code: KeyCode, workspace: WorkspaceId, agent: &AgentName) -> Key {
        if let Some(key) = self.choose_name(code) {
            return key;
        }
        let Some((purpose, text)) = &mut self.typing else {
            return Key::Ignored;
        };
        match code {
            KeyCode::Up | KeyCode::Down if *purpose == Purpose::Time => {
                let count = DAYS.len();
                let step = if code == KeyCode::Up { count - 1 } else { 1 };
                let next = DAYS
                    .iter()
                    .position(|day| day == text)
                    .map_or(0, |at| (at + step) % count);
                DAYS[next].clone_into(text);
            }
            KeyCode::Char(c) => text.push(c),
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Esc => self.typing = None,
            KeyCode::Enter => {
                let (purpose, text) = (*purpose, text.trim().to_owned());
                // An empty correction or note is not sent; an empty search shows everything.
                if text.is_empty() && matches!(purpose, Purpose::Add | Purpose::Correct) {
                    return Key::Done;
                }
                self.typing = None;
                return self.typed(purpose, text, workspace, agent);
            }
            _ => {}
        }
        self.seek()
            .map_or(Key::Done, |(agent, text)| Key::Names(agent, text))
    }

    pub(super) fn suggestions(&self) -> &[EntityMatch] {
        match (&self.typing, &self.names) {
            (Some((Purpose::Entity, typed)), Some((asked, view))) if typed.trim() == asked => {
                &view.matches
            }
            _ => &[],
        }
    }

    fn seek(&mut self) -> Option<(AgentName, String)> {
        let Some((Purpose::Entity, typed)) = &self.typing else {
            return None;
        };
        let typed = typed.trim();
        let known = self.names.as_ref().is_some_and(|(asked, _)| asked == typed);
        if self.seeking || typed.is_empty() || known {
            return None;
        }
        let ask = (self.graph_reader.clone()?, typed.to_owned());
        self.seeking = true;
        Some(ask)
    }

    pub(super) fn named(
        &mut self,
        text: String,
        view: Option<EntitiesView>,
    ) -> Option<(AgentName, String)> {
        self.seeking = false;
        self.pick = 0;
        self.names = Some((text, view.unwrap_or_default()));
        self.seek()
    }

    fn typed(
        &mut self,
        purpose: Purpose,
        text: String,
        workspace: WorkspaceId,
        agent: &AgentName,
    ) -> Key {
        let request = match purpose {
            Purpose::Search => {
                self.query = text;
                self.index = 0;
                None
            }
            Purpose::Add => Some(Request::Remember {
                workspace,
                draft: MemoryDraft {
                    content: text,
                    kind: MemoryKind::Fact,
                    urgency: Urgency::Knowledge,
                    owner: Some(agent.clone()),
                    topics: Vec::new(),
                },
            }),
            Purpose::Correct => self.revision(
                workspace,
                MemoryEdit {
                    content: Some(text),
                    ..MemoryEdit::default()
                },
            ),
            Purpose::Topics => self.revision(
                workspace,
                MemoryEdit {
                    topics: Some(
                        text.split([',', ' '])
                            .filter(|t| !t.is_empty())
                            .map(str::to_owned)
                            .collect(),
                    ),
                    ..MemoryEdit::default()
                },
            ),
            Purpose::Entity => {
                let query = ConnectionQuery {
                    alias: (!text.is_empty()).then_some(text),
                    entity: None,
                    private: None,
                    before: None,
                    ..self.graph_query
                };
                return self.follow(query, true);
            }
            Purpose::Time => {
                let zone = when::zone();
                match when::parse(&text, when::today(&zone), &zone) {
                    Ok(valid) => {
                        let query = ConnectionQuery {
                            valid_at: valid.map(Timestamp),
                            recorded_through: None,
                            before: None,
                            ..self.graph_query.clone()
                        };
                        return self.follow(query, true);
                    }
                    Err(why) => {
                        self.graph_error = Some(why);
                        return Key::Done;
                    }
                }
            }
        };
        Key::Ask(self.ask(request))
    }

    // The revision on screen, so a change made elsewhere meanwhile is not overwritten.
    fn revision(&self, workspace: WorkspaceId, edit: MemoryEdit) -> Option<Request> {
        let note = self.note()?;
        Some(Request::Revise {
            workspace,
            memory: note.id,
            expected: note.revision,
            edit,
        })
    }

    fn note_key(&mut self, code: KeyCode, workspace: WorkspaceId, agent: &AgentName) -> Key {
        match code {
            KeyCode::Char('?') => return Key::Ignored,
            KeyCode::Esc => {
                if let Some((open, scroll)) = self.graph_source_return.take() {
                    self.mode = Mode::Connections;
                    self.open = open;
                    self.scroll = scroll;
                    return Key::Ask(self.ask(None));
                }
                self.open = None;
                return Key::Done;
            }
            KeyCode::Up => self.scroll = self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll = self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll = self.scroll.saturating_sub(8),
            KeyCode::PageDown => self.scroll = self.scroll.saturating_add(8),
            KeyCode::Char('g') => {
                let used = self
                    .loaded
                    .as_ref()
                    .and_then(|l| l.detail.as_ref())
                    .and_then(|d| d.used_by.first());
                return used.map_or(Key::Done, |used| Key::Open(used.run));
            }
            _ => {}
        }
        let Some(note) = self.note() else {
            return Key::Done;
        };
        let request = match code {
            KeyCode::Char('y' | 'n') if note.status == MemoryStatus::Proposed => {
                let (memory, accept) = (note.id, code == KeyCode::Char('y'));
                let other = self.held.is_some_and(|(_, held, _)| held != memory);
                let earlier = other.then(|| self.save_held()).flatten();
                self.held = Some((workspace, memory, accept));
                return earlier.map_or(Key::Done, Key::Ask);
            }
            KeyCode::Char('e') => {
                self.typing = Some((Purpose::Correct, note.content.replace('\n', " ")));
                None
            }
            KeyCode::Char('t') => {
                self.typing = Some((Purpose::Topics, note.topics.join(" ")));
                None
            }
            KeyCode::Char('f') => {
                self.confirming = true;
                None
            }
            KeyCode::Char('u') => {
                let urgency = match note.urgency {
                    Urgency::Knowledge => Urgency::Decision,
                    Urgency::Decision => Urgency::Rule,
                    Urgency::Rule => Urgency::Knowledge,
                };
                self.revision(
                    workspace,
                    MemoryEdit {
                        urgency: Some(urgency),
                        ..MemoryEdit::default()
                    },
                )
            }
            KeyCode::Char('p') if note.owner.is_some() => {
                self.sharing = true;
                None
            }
            KeyCode::Char('p') => {
                let owner = Some(agent.clone());
                self.revision(
                    workspace,
                    MemoryEdit {
                        owner: Some(owner),
                        ..MemoryEdit::default()
                    },
                )
            }
            _ => None,
        };
        match request {
            Some(request) => Key::Ask(self.ask(Some(request))),
            None => Key::Done,
        }
    }

    fn note_shortcuts(&self, note: &MemoryView) -> Vec<(char, &'static str)> {
        let mut found = Vec::new();
        if note.status == MemoryStatus::Proposed {
            found.extend([('y', "accept this note"), ('n', "reject this note")]);
        }
        let sharing = if note.owner.is_some() {
            "share it with every agent"
        } else {
            "make it private"
        };
        found.extend([
            ('e', "correct this note"),
            ('f', "forget this note"),
            ('p', sharing),
            ('t', "change its topics"),
        ]);
        if self.held.is_none() {
            found.push(('u', "how important it is"));
        }
        found
    }

    pub(super) fn shortcuts(&self) -> Vec<(char, &'static str)> {
        let mut found = Vec::new();
        if self.held.is_some() {
            found.push(('u', "undo that answer"));
        }
        if self.mode == Mode::Connections {
            found.extend(self.graph_shortcuts());
        }
        let detail = self.loaded.as_ref().and_then(|l| l.detail.as_deref());
        let mut more = Vec::new();
        if self.open.is_some() {
            more.extend(self.note().iter().flat_map(|n| self.note_shortcuts(n)));
            if detail.is_some_and(|d| !d.used_by.is_empty()) {
                more.push(('g', "open the task that used it"));
            }
        } else {
            if self.wide.get()
                && self.mode != Mode::Connections
                && let Some(shown) = detail.filter(|d| Some(d.memory.id) == self.selected())
            {
                more.extend(self.note_shortcuts(&shown.memory));
            }
            more.extend([
                ('a', "add a note"),
                ('v', "show one kind of note"),
                ('o', "show one agent's notes"),
            ]);
            if let Some(loaded) = &self.loaded {
                let (learning, tidying) = match (self.learning_off(), loaded.learning.dreaming) {
                    (true, _) => ("turn automatic learning on", None),
                    (_, true) => ("turn automatic learning off", Some("stop tidying up")),
                    (_, false) => ("turn automatic learning off", Some("tidy up notes now")),
                };
                more.extend([('l', learning), ('d', tidying.unwrap_or(learning))]);
                if tidying.is_some() && !loaded.learning.dreaming {
                    more.push(('D', "go through all older tasks"));
                }
            }
        }
        for (key, does) in more {
            if found.iter().all(|(taken, _)| *taken != key) {
                found.push((key, does));
            }
        }
        found
    }

    /// The keys that do something here.
    pub(super) fn keys(&self, sep: &str) -> String {
        if self.confirming {
            return format!("enter forget {sep} any other key keeps it");
        }
        if self.typing.is_some() {
            return format!("enter done {sep} esc cancel");
        }
        if self.sharing {
            return format!("enter share {sep} any other key keeps it private");
        }
        if self.open.is_some() {
            return format!("e correct {sep} f forget {sep} esc back");
        }
        if self.graph_focused() {
            return format!("enter follow {sep} / search {sep} left/right views");
        }
        if self.mode == Mode::Changes {
            return format!("/ search {sep} a add {sep} left/right views");
        }
        format!("/ search {sep} a add {sep} v kind {sep} o whose {sep} left/right views")
    }
}

pub(crate) fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".to_owned(),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

pub(super) fn scope(owner: Option<&AgentName>) -> String {
    owner.map_or_else(|| "shared".to_owned(), |name| format!("@{name}"))
}

pub(super) fn who(author: Author) -> &'static str {
    match author {
        Author::User => "you",
        Author::Agent => "the agent",
        Author::Learned => "automatic learning",
    }
}

/// Performs a change if there is one, then reads what the view shows.
pub(super) async fn load(
    client: &crate::client::Client,
    workspace: WorkspaceId,
    ask: Ask,
) -> Result<Box<Loaded>, ClientError> {
    use crate::client::expect_reply;
    let mut left = None;
    if let Some(change) = ask.change
        && let Response::Forgotten(erased) = client.call(*change).await?
    {
        left = erased.left;
    }
    let query = (!ask.query.is_empty()).then(|| ask.query.clone());
    let request = Request::Memories {
        workspace,
        query,
        history: false,
        limit: 100,
    };
    let notes = expect_reply!(client.call(request).await, Memories)?;
    let request = Request::MemoryTimeline {
        workspace,
        limit: 100,
    };
    let changes = expect_reply!(client.call(request).await, Timeline)?;
    let request = Request::Learning {
        workspace,
        set: None,
        limit: None,
    };
    let learning = expect_reply!(client.call(request).await, Learning)?;
    let detail = match ask.open {
        Some(memory) => {
            let request = Request::Memory { workspace, memory };
            match expect_reply!(client.call(request).await, MemoryDetail) {
                Ok(detail) => Some(detail),
                // It was forgotten.
                Err(ClientError::Refused(_)) => None,
                Err(error) => return Err(error),
            }
        }
        None => None,
    };
    let graph = if let Some((agent, query)) = ask.graph {
        let request = Request::Connections {
            workspace,
            agent: agent.clone(),
            query: query.clone(),
        };
        Some((
            (agent, query),
            expect_reply!(client.call(request).await, Connections)?,
        ))
    } else {
        None
    };
    Ok(Box::new(Loaded {
        query: ask.query,
        notes,
        changes,
        learning,
        detail,
        graph,
        left,
    }))
}
