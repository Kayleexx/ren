//! The Memory view: what is remembered, where it came from and how it changed. Every change is
//! asked of the daemon and shown only once it has answered.

use super::theme::{Background, Theme, ends, fit, window, wrap};
use crate::client::ClientError;
use crossterm::event::KeyCode;
use protocol::{
    AgentName, Author, LearningView, MemoryChange, MemoryDetail, MemoryDraft, MemoryEdit, MemoryId,
    MemoryKind, MemoryStatus, MemoryView, Request, RunId, Urgency, WorkspaceId,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::cell::Cell;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Remembered,
    Changes,
    Connections,
}

const MODES: [(Mode, &str); 3] = [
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
}

#[derive(Debug)]
pub(super) struct Loaded {
    pub query: String,
    pub notes: Vec<MemoryView>,
    pub changes: Vec<MemoryChange>,
    pub learning: LearningView,
    /// The open note, if it still exists.
    pub detail: Option<Box<MemoryDetail>>,
}

/// What to ask the daemon: optionally a change, then the state to show.
#[derive(Debug)]
pub(super) struct Ask {
    pub change: Option<Box<Request>>,
    pub query: String,
    pub open: Option<MemoryId>,
}

#[derive(Debug, Default)]
pub(super) struct MemoryPage {
    pub mode: Mode,
    pub query: String,
    pub typing: Option<(Purpose, String)>,
    /// Asked to forget; only Enter goes through with it.
    pub confirming: bool,
    pub open: Option<MemoryId>,
    pub loaded: Option<Box<Loaded>>,
    /// Something may have changed since it was loaded.
    pub stale: bool,
    index: usize,
    scroll: u16,
    kind: usize,
    owner: Option<Option<AgentName>>,
    pub sharing: bool,
    pub wide: Cell<bool>,
    peeked: Option<MemoryId>,
}

const KINDS: [(&str, Option<MemoryKind>); 4] = [
    ("all", None),
    ("knowledge", Some(MemoryKind::Fact)),
    ("methods", Some(MemoryKind::Method)),
    ("experiences", Some(MemoryKind::Experience)),
];
const SPLIT_AT: u16 = 84;

pub(super) enum Key {
    /// Not a key of this view.
    Ignored,
    Done,
    Ask(Box<Ask>),
    Open(RunId),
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
        })
    }

    fn peek(&self) -> Option<MemoryId> {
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

    fn notes(&self) -> Vec<&MemoryView> {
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

    pub(super) fn receive(&mut self, loaded: Box<Loaded>) {
        // A reply to an earlier search is not what is being looked for.
        if loaded.query != self.query {
            return;
        }
        if loaded.detail.is_none() && self.open.is_some() {
            self.open = None;
            self.confirming = false;
        }
        self.loaded = Some(loaded);
        self.index = self.index.min(self.rows().saturating_sub(1));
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

    pub(super) fn paste(&mut self, text: &str) {
        if let Some((_, typed)) = &mut self.typing {
            typed.push_str(&text.replace('\n', " "));
        }
    }

    pub(super) fn cancel_input(&mut self) {
        self.typing = None;
        self.confirming = false;
        self.sharing = false;
    }

    pub(super) fn key(&mut self, code: KeyCode, workspace: WorkspaceId, agent: &AgentName) -> Key {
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
        if self.open.is_some() {
            return self.note_key(code, workspace, agent);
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
            KeyCode::Enter => {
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
            KeyCode::Char('l') => {
                let Some(loaded) = &self.loaded else {
                    return Key::Done;
                };
                let request = Request::Learning {
                    workspace,
                    set: Some(!loaded.learning.enabled),
                };
                return Key::Ask(self.ask(Some(request)));
            }
            KeyCode::Esc if !self.query.is_empty() => {
                self.query.clear();
                self.index = 0;
                return Key::Ask(self.ask(None));
            }
            _ => return Key::Ignored,
        };
        let at = MODES.iter().position(|(m, _)| *m == self.mode).unwrap_or(0);
        self.mode = MODES[(at + step) % MODES.len()].0;
        self.index = 0;
        Key::Done
    }

    fn type_key(&mut self, code: KeyCode, workspace: WorkspaceId, agent: &AgentName) -> Key {
        let Some((purpose, text)) = &mut self.typing else {
            return Key::Ignored;
        };
        match code {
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
        Key::Done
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
            KeyCode::Esc => {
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
                Some(Request::Review {
                    workspace,
                    memory: note.id,
                    accept: code == KeyCode::Char('y'),
                })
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
        format!("/ search {sep} a add {sep} v kind {sep} o owner {sep} left/right views")
    }
}

pub(super) fn ago(seconds: u64) -> String {
    match seconds {
        0..60 => "just now".to_owned(),
        60..3_600 => format!("{}m ago", seconds / 60),
        3_600..86_400 => format!("{}h ago", seconds / 3_600),
        _ => format!("{}d ago", seconds / 86_400),
    }
}

fn kind(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Experience => "experience",
        MemoryKind::Fact => "knowledge",
        MemoryKind::Method => "method",
    }
}

fn scope(owner: Option<&AgentName>) -> String {
    owner.map_or_else(|| "shared".to_owned(), |name| format!("@{name}"))
}

fn who(author: Author) -> &'static str {
    match author {
        Author::User => "you",
        Author::Agent => "the agent",
        Author::Learned => "background learning",
    }
}

pub(super) fn draw(
    page: &MemoryPage,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    elapsed: impl Fn(protocol::Timestamp) -> u64,
) {
    let g = theme.glyphs;
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    let mut names = Vec::new();
    for (mode, name) in MODES {
        let style = if mode == page.mode {
            theme.accent
        } else {
            theme.muted
        };
        names.push(Span::styled(name, style));
        names.push(Span::raw("  "));
    }
    let learning = page.loaded.as_ref().map(|l| &l.learning);
    let state = learning.map_or_else(String::new, |view| {
        let waiting = match view.pending {
            0 => String::new(),
            n => format!(" {} {n} waiting for a quiet moment", g.sep),
        };
        let on = if view.enabled { "on" } else { "off" };
        format!("learning {on}{waiting} {} l switches", g.sep)
    });
    lines.push(ends(
        names,
        vec![Span::styled(state, theme.muted)],
        area.width,
    ));
    lines.push(theme.rule(area.width));
    if let Some(problem) = learning.and_then(|l| l.last_error.as_deref()) {
        let problem = format!("learning had a problem: {problem}");
        lines.push(Line::styled(
            fit(&problem, width, g.ellipsis),
            theme.attention,
        ));
    }

    let typed = page.typing.as_ref().map(|(purpose, text)| {
        let label = match purpose {
            Purpose::Search => "search",
            Purpose::Add => "remember",
            Purpose::Correct => "correct",
            Purpose::Topics => "topics",
        };
        (label, text.clone())
    });
    if let Some((label, text)) = typed {
        for (n, part) in wrap(&text, width.saturating_sub(label.len() + 3))
            .into_iter()
            .enumerate()
        {
            let lead = if n == 0 { label } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!("{lead:<w$}  ", w = label.len()), theme.accent),
                Span::styled(part, theme.strong),
            ]));
        }
        lines.push(Line::default());
    } else if !page.query.is_empty() {
        let shown = format!("matching \"{}\" {} esc shows all", page.query, g.sep);
        lines.push(Line::styled(fit(&shown, width, g.ellipsis), theme.muted));
    }
    if page.mode != Mode::Changes && page.typing.is_none() {
        let owner = match &page.owner {
            None => "everyone".to_owned(),
            Some(owner) => scope(owner.as_ref()),
        };
        let filters = format!("{} {} {owner}", KINDS[page.kind].0, g.sep);
        lines.push(Line::styled(fit(&filters, width, g.ellipsis), theme.muted));
    }
    let used = lines.len() as u16;
    frame.render_widget(Paragraph::new(lines), area);
    let body = Rect::new(
        area.x,
        area.y + used.min(area.height),
        area.width,
        area.height.saturating_sub(used),
    );
    page.wide.set(area.width >= SPLIT_AT);
    let Some(loaded) = &page.loaded else {
        let waiting = Line::styled("asking the daemon", theme.muted);
        frame.render_widget(Paragraph::new(waiting), body);
        return;
    };
    let (list, detail) = if page.wide.get() {
        let side = (body.width * 2 / 5).max(34);
        let list = Rect::new(body.x, body.y, side, body.height);
        let rest = body.width.saturating_sub(side + 3);
        let detail = Rect::new(body.x + side + 3, body.y, rest, body.height);
        (Some(list), Some(detail))
    } else if page.open.is_some() {
        (None, Some(body))
    } else {
        (Some(body), None)
    };
    if let Some(list) = list {
        let rows = list_lines(page, loaded, theme, list, &elapsed);
        frame.render_widget(Paragraph::new(rows), list);
    }
    let Some(area) = detail else {
        return;
    };
    let width = usize::from(area.width);
    let wanted = page.open.or(page.peek());
    let shown = match loaded
        .detail
        .as_ref()
        .filter(|d| Some(d.memory.id) == wanted)
    {
        Some(detail) if page.mode == Mode::Connections => {
            connection_lines(detail, theme, width, &elapsed)
        }
        Some(detail) => note_lines(page, detail, theme, width, &elapsed),
        None if wanted.is_some() => vec![Line::styled("asking the daemon", theme.muted)],
        None => Vec::new(),
    };
    let most = shown.len().saturating_sub(usize::from(area.height));
    let scroll = if page.open.is_some() {
        usize::from(page.scroll).min(most)
    } else {
        0
    };
    let shown: Vec<Line<'static>> = shown.into_iter().skip(scroll).collect();
    frame.render_widget(Paragraph::new(shown), area);
}

fn entry(
    theme: &Theme,
    selected: bool,
    text: &str,
    about: &str,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let room = width.saturating_sub(2);
    let (mark, background, title) = if selected {
        (g.pointer, theme.selected, theme.accent)
    } else {
        (" ", Style::new(), theme.strong)
    };
    let mut wrapped = wrap(text, room);
    if wrapped.len() > 2 {
        wrapped.truncate(2);
        if let Some(last) = wrapped.last_mut() {
            *last = fit(&format!("{last}{}", g.ellipsis), room, g.ellipsis);
        }
    }
    let row = |lead: &str, text: &str, style: Style| {
        let text = fit(text, room, g.ellipsis);
        let pad = " ".repeat(room.saturating_sub(Span::raw(text.as_str()).width()));
        Line::styled(format!("{lead} {text}{pad}"), style.bg_of(background))
    };
    let mut lines: Vec<Line<'static>> = wrapped
        .iter()
        .enumerate()
        .map(|(n, part)| row(if n == 0 { mark } else { " " }, part, title))
        .collect();
    lines.push(row(" ", about, theme.muted));
    lines.push(Line::default());
    lines
}

fn list_lines(
    page: &MemoryPage,
    loaded: &Loaded,
    theme: &Theme,
    area: Rect,
    elapsed: &impl Fn(protocol::Timestamp) -> u64,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let width = usize::from(area.width);
    let rows = (usize::from(area.height) / 4).max(1);
    let quiet = |text: &str| {
        wrap(text, width)
            .into_iter()
            .map(|line| Line::styled(line, theme.muted))
            .collect::<Vec<_>>()
    };
    let mut lines = Vec::new();
    if page.mode != Mode::Changes {
        let notes = page.notes();
        if notes.is_empty() && loaded.notes.is_empty() && page.query.is_empty() {
            return quiet(
                "Nothing remembered yet. Finished tasks are noted as experiences; press a to \
                 write something down.",
            );
        }
        if notes.is_empty() {
            return quiet("No note matches.");
        }
        for at in window(page.index, notes.len(), rows) {
            let note = notes[at];
            let mut about = vec![kind(note.kind).to_owned()];
            if note.urgency != Urgency::Knowledge {
                about.push(note.urgency.as_str().to_owned());
            }
            about.push(scope(note.owner.as_ref()));
            about.push(ago(elapsed(note.updated_at)));
            if note.status != MemoryStatus::Current {
                about.insert(0, format!("{}, needs review", note.status.as_str()));
            }
            let about = about.join(&format!(" {} ", g.sep));
            lines.extend(entry(theme, at == page.index, &note.content, &about, width));
        }
        return lines;
    }
    if loaded.changes.is_empty() {
        return quiet("No knowledge has been added or changed yet.");
    }
    for at in window(page.index, loaded.changes.len(), rows) {
        let change = &loaded.changes[at];
        let revision = &change.revision;
        let text = match &change.previous {
            _ if change.status == MemoryStatus::Forgotten => "something was forgotten".to_owned(),
            Some(old) if *old != revision.content => {
                format!("{} {} was: {old}", revision.content, g.sep)
            }
            _ => revision.content.clone(),
        };
        let verb = match &change.previous {
            _ if change.status == MemoryStatus::Forgotten => "forgotten",
            None if change.status == MemoryStatus::Proposed => "proposed",
            None => "added",
            Some(old) if *old != revision.content => "corrected",
            Some(_) => "topics, urgency or sharing set",
        };
        let about = format!(
            "{verb} by {} {} {} {} {}",
            who(revision.author),
            g.sep,
            scope(revision.owner.as_ref()),
            g.sep,
            ago(elapsed(revision.recorded_at))
        );
        lines.extend(entry(theme, at == page.index, &text, &about, width));
    }
    lines
}

fn connection_lines(
    detail: &MemoryDetail,
    theme: &Theme,
    width: usize,
    elapsed: &impl Fn(protocol::Timestamp) -> u64,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = Vec::new();
    let mut say = |text: &str, style: Style, indent: usize| {
        let pad = " ".repeat(indent);
        for line in wrap(text, width.saturating_sub(indent)) {
            lines.push(Line::styled(format!("{pad}{line}"), style));
        }
    };
    say("CAME FROM", theme.muted, 0);
    if detail.evidence.is_empty() {
        say("no recorded source", theme.muted, 2);
    }
    for source in &detail.evidence {
        let said = if source.source.is_empty() {
            "a task since removed"
        } else {
            &source.source
        };
        let when = ago(elapsed(source.observed_at));
        say(&format!("{said} {} {when}", g.sep), Style::new(), 2);
    }
    say("", theme.muted, 0);
    say("THIS NOTE", theme.muted, 0);
    say(&detail.memory.content, theme.accent, 2);
    say("", theme.muted, 0);
    say("GIVEN TO", theme.muted, 0);
    if detail.used_by.is_empty() {
        say("no task yet", theme.muted, 2);
    }
    for used in &detail.used_by {
        let again = if used.refreshed > 0 {
            format!(" {} refreshed when this changed", g.sep)
        } else {
            String::new()
        };
        let task = format!("@{} {} {}{again}", used.agent, g.sep, used.input);
        say(&task, Style::new(), 2);
    }
    say("", theme.muted, 0);
    say(
        &format!(
            "g opens the latest of those tasks {} being given a note does not prove it was used",
            g.sep
        ),
        theme.muted,
        0,
    );
    lines
}

fn note_lines(
    page: &MemoryPage,
    detail: &MemoryDetail,
    theme: &Theme,
    width: usize,
    elapsed: &impl Fn(protocol::Timestamp) -> u64,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let note = &detail.memory;
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut say = |text: &str, style: Style, indent: usize| {
        let pad = " ".repeat(indent);
        for line in wrap(text, width.saturating_sub(indent)) {
            lines.push(Line::styled(format!("{pad}{line}"), style));
        }
    };
    say(&note.content, theme.strong, 0);
    let sees = match (&note.owner, note.urgency) {
        (Some(owner), _) => format!("private to @{owner}"),
        (None, Urgency::Rule) => "shared: every agent follows it".to_owned(),
        (None, _) => "shared with agents allowed to read shared notes".to_owned(),
    };
    let raised = |urgency: Urgency| match urgency {
        Urgency::Knowledge => String::new(),
        urgency => format!("{} {} ", urgency.as_str(), g.sep),
    };
    say(
        &format!(
            "{} {} {}{sees}",
            kind(note.kind),
            g.sep,
            raised(note.urgency)
        ),
        theme.muted,
        0,
    );
    if !note.topics.is_empty() {
        say(
            &format!("topics: {}", note.topics.join(", ")),
            theme.muted,
            0,
        );
    }
    if note.status == MemoryStatus::Proposed {
        let what = match note.replaces {
            Some(_) => "A proposed change. Accepting it updates the note it is about.",
            None => "Proposed: nothing quoted shows it, so it is not used yet.",
        };
        say(what, theme.attention, 0);
        say("y accept    n reject", theme.attention, 0);
    }
    if page.sharing {
        say(
            "Share this with the project? Agents allowed to read shared notes will be given it. \
             Enter shares.",
            theme.attention,
            0,
        );
    }
    if page.confirming {
        say(
            "Forget this? Its text and what was derived from it are erased, and tasks that saw \
             it are no longer replayed to models. Your task history and backups keep what they \
             already hold. Enter forgets.",
            theme.error,
            0,
        );
    }
    say(
        &format!(
            "u urgency {} p {} {} t topics",
            g.sep,
            if note.owner.is_some() {
                "share"
            } else {
                "make private"
            },
            g.sep
        ),
        theme.muted,
        0,
    );
    say("", theme.muted, 0);
    say("sources", theme.accent, 0);
    for source in &detail.evidence {
        let said = match &source.quote {
            Some(quote) => format!("\"{quote}\""),
            None if source.source.is_empty() => "a task since removed".to_owned(),
            None => source.source.clone(),
        };
        let said = format!("{said} {} {}", g.sep, ago(elapsed(source.observed_at)));
        say(&said, theme.strong, 2);
    }
    say("history", theme.accent, 0);
    for revision in &detail.revisions {
        let about = format!(
            "{} {} {}{}",
            who(revision.author),
            g.sep,
            raised(revision.urgency),
            ago(elapsed(revision.recorded_at))
        );
        say(&about, theme.muted, 2);
        say(&revision.content, theme.strong, 4);
    }
    say("given to (g opens the latest)", theme.accent, 0);
    if detail.used_by.is_empty() {
        say("no task yet", theme.muted, 2);
    }
    for used in &detail.used_by {
        let again = if used.refreshed > 0 {
            format!(" {} refreshed when this changed", g.sep)
        } else {
            String::new()
        };
        say(
            &format!("@{} {} {}{again}", used.agent, g.sep, used.input),
            theme.strong,
            2,
        );
    }
    lines
}

/// Performs a change if there is one, then reads what the view shows.
pub(super) async fn load(
    client: &crate::client::Client,
    workspace: WorkspaceId,
    ask: Ask,
) -> Result<Box<Loaded>, ClientError> {
    use crate::client::expect_reply;
    if let Some(change) = ask.change {
        client.call(*change).await?;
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
    Ok(Box::new(Loaded {
        query: ask.query,
        notes,
        changes,
        learning,
        detail,
    }))
}
