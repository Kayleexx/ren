use super::{
    app::{App, Click, Effect, Overlay, View, elapsed},
    attention::Needed,
    inline::Asked,
    permissions::explained,
    runs,
    theme::{Theme, fit},
};
use protocol::{ActivityKind, Ending, RunId, state::RunState};
use ratatui::{
    Frame,
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::HashSet;

const LIMIT: usize = 12;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Done,
    Working,
    Needs,
    Stopped,
    Short,
    Unsure,
    Again,
    Learned,
}

pub(super) struct Entry {
    mark: Mark,
    age: Option<u64>,
    who: String,
    what: String,
    link: &'static str,
    click: Click,
}

fn quoted(text: &str) -> String {
    format!(
        "“{}”",
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    )
}

pub(super) fn entries(app: &App) -> Vec<Entry> {
    let mut found = Vec::new();
    for approval in app.attention.approvals() {
        if app.attention.postponed(Needed::Answer(approval.operation)) {
            continue;
        }
        let (name, _) = explained(&approval.tool);
        found.push(Entry {
            mark: Mark::Needs,
            age: None,
            who: format!("@{}", approval.agent),
            what: match app.runs.iter().find(|run| run.id == approval.run) {
                Some(run) => format!(
                    "needs your answer to {}: {}",
                    name.to_lowercase(),
                    quoted(&run.input)
                ),
                None => format!("needs your answer to {}", name.to_lowercase()),
            },
            link: "answer",
            click: Click::Answer(approval.operation),
        });
    }
    let mut told: HashSet<RunId> = HashSet::new();
    for held in app.attention.stopped() {
        told.insert(held.run);
        if app.attention.postponed(Needed::Decide(held.run)) {
            continue;
        }
        found.push(Entry {
            mark: Mark::Needs,
            age: None,
            who: format!("@{}", held.agent),
            what: format!(
                "{}: {}",
                super::attention::briefly(held.stop),
                quoted(&held.goal)
            ),
            link: "decide",
            click: Click::Run(held.run),
        });
    }
    for held in app.attention.broken() {
        told.insert(held.run);
        if app.attention.postponed(Needed::Broke(held.run)) {
            continue;
        }
        let claims = format!("{} of {} broke", held.broken, held.total);
        found.push(Entry {
            mark: Mark::Needs,
            age: None,
            who: format!("@{}", held.agent),
            what: format!("no longer true, {claims}: {}", quoted(&held.input)),
            link: "open",
            click: Click::Run(held.run),
        });
    }
    for run in app.attention.interrupted() {
        told.insert(run.id);
        if app.attention.postponed(Needed::Review(run.id)) {
            continue;
        }
        found.push(Entry {
            mark: Mark::Needs,
            age: None,
            who: format!("@{}", run.agent),
            what: format!("stopped half way through a change: {}", quoted(&run.input)),
            link: "see",
            click: Click::Review(run.id),
        });
    }
    for run in app.attention.reviews() {
        told.insert(run.id);
        if app.attention.postponed(Needed::Review(run.id)) {
            continue;
        }
        found.push(Entry {
            mark: Mark::Needs,
            age: None,
            who: format!("@{}", run.agent),
            what: format!("changes to review: {}", quoted(&run.input)),
            link: "review",
            click: Click::Review(run.id),
        });
    }
    for item in app.attention.items() {
        let (mark, what, link) = match item.kind {
            ActivityKind::Recovered => (Mark::Again, "carried on after an interruption", "open"),
            ActivityKind::Repaired => (
                Mark::Again,
                "redid part of it after a change",
                "what changed",
            ),
            _ => continue,
        };
        told.insert(item.run.id);
        found.push(Entry {
            mark,
            age: Some(elapsed(item.run.created_at)),
            who: format!("@{}", item.run.agent),
            what: format!("{what}: {}", quoted(&item.run.input)),
            link,
            click: Click::Run(item.run.id),
        });
    }
    for run in &app.runs {
        let asking = app.attention.approvals().iter().any(|a| a.run == run.id);
        if told.contains(&run.id) || asking {
            continue;
        }
        let parent = run
            .parent
            .and_then(|id| app.runs.iter().find(|r| r.id == id))
            .map(|r| format!(" for @{}", r.agent))
            .unwrap_or_default();
        let task = quoted(&run.input);
        let (mark, what, link) = match run.status {
            RunState::Completed => (
                match run.ending() {
                    _ if super::tasks::undone(run) => Mark::Unsure,
                    Some(Ending::NotWorking | Ending::Stuck) => Mark::Short,
                    Some(Ending::NotChecked | Ending::Done) => Mark::Unsure,
                    _ => Mark::Done,
                },
                if super::tasks::undone(run) {
                    format!("made changes you undid, {task}{parent}")
                } else {
                    match run.ending() {
                        Some(Ending::Passed) => format!("tests pass, {task}{parent}"),
                        Some(Ending::Done) => {
                            format!("done, old tests still fail: {task}{parent}")
                        }
                        Some(Ending::NotWorking) => {
                            format!("didn't work: {task}{parent}")
                        }
                        Some(Ending::Stuck) => {
                            format!("not finished: {task}{parent}")
                        }
                        Some(Ending::NotChecked) => {
                            format!("not checked: {task}{parent}")
                        }
                        _ => format!("answered {task}{parent}"),
                    }
                },
                "read the answer",
            ),
            RunState::Failed => (
                Mark::Stopped,
                format!("could not finish {task}{parent}"),
                "see why",
            ),
            RunState::Cancelled => (Mark::Stopped, format!("stopped {task}{parent}"), "open"),
            RunState::Waiting => (
                Mark::Needs,
                match &run.waiting {
                    Some(reason) => format!("is waiting: {reason}"),
                    None => format!("is waiting on {task}"),
                },
                "open",
            ),
            _ => (
                Mark::Working,
                format!("is working on {task}{parent}"),
                "watch",
            ),
        };
        found.push(Entry {
            mark,
            age: Some(elapsed(run.created_at)),
            who: format!("@{}", run.agent),
            what,
            link,
            click: Click::Run(run.id),
        });
    }
    let proposals = app.attention.proposals();
    if proposals > 0 {
        let plural = if proposals == 1 { "" } else { "s" };
        found.insert(
            found.iter().take_while(|e| e.mark == Mark::Needs).count(),
            Entry {
                mark: Mark::Learned,
                age: None,
                who: String::new(),
                what: format!("{proposals} connection{plural} from your words ready to review"),
                link: "review",
                click: Click::View(View::Memory),
            },
        );
    }
    found.truncate(LIMIT);
    found
}

fn age(seconds: Option<u64>) -> String {
    match seconds {
        None => "now".to_owned(),
        Some(s) if s < 90 => "just now".to_owned(),
        Some(s) if s < 5400 => format!("{} min", s / 60),
        Some(s) if s < 129_600 => format!("{} h", s / 3600),
        Some(s) => format!("{} d", s / 86_400),
    }
}

fn glyph(theme: &Theme, mark: Mark) -> (&'static str, Style) {
    let g = theme.glyphs;
    match mark {
        Mark::Done => (g.done, theme.accent),
        Mark::Working => (g.online, theme.accent),
        Mark::Needs => (g.alert, theme.attention),
        Mark::Stopped => (g.failed, theme.attention),
        Mark::Short => (g.alert, theme.attention),
        Mark::Unsure => (g.offline, theme.attention),
        Mark::Again => (if theme.unicode { "↻" } else { "~" }, theme.muted),
        Mark::Learned => (if theme.unicode { "◇" } else { "+" }, theme.attention),
    }
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let all = entries(app);
    if all.is_empty() || area.height < 2 {
        return;
    }
    let ellipsis = theme.glyphs.ellipsis;
    let rows = usize::from(area.height) / 2;
    let start = app.entry.map_or(0, |at| (at + 1).saturating_sub(rows));
    for (offset, entry) in all.iter().skip(start).take(rows).enumerate() {
        let n = start + offset;
        let y = area.y + offset as u16 * 2;
        let chosen = app.entry == Some(n);
        let (mark, style) = glyph(theme, entry.mark);
        let lead = format!("{:>8}  ", age(entry.age));
        let room = usize::from(area.width).saturating_sub(lead.chars().count() + 3);
        let who = if entry.who.is_empty() {
            String::new()
        } else {
            format!("{} ", entry.who)
        };
        let text = fit(&format!("{who}{}", entry.what), room, ellipsis);
        let first = Line::from(vec![
            Span::styled(format!("{mark} "), style),
            Span::styled(lead, theme.muted),
            Span::raw(text),
        ]);
        let second = Line::from(vec![
            Span::raw(" ".repeat(12)),
            Span::styled(
                match app.composer.is_empty() {
                    true => format!("{} {}", entry.link, theme.glyphs.enter),
                    false => entry.link.to_string(),
                },
                if chosen { theme.accent } else { theme.muted },
            ),
        ]);
        let block = Rect::new(area.x, y, area.width, 2.min(area.bottom() - y));
        if chosen {
            frame.buffer_mut().set_style(block, theme.selected);
        }
        frame.render_widget(Paragraph::new(vec![first, second]), block);
        theme.target(block, Click::Entry(n));
    }
}

impl App {
    pub(super) fn journal_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        if !self.lounging()
            || !self.composer.is_empty()
            || self.composer.helper.is_some()
            || key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
        {
            return None;
        }
        let count = entries(self).len();
        match (key.code, self.entry) {
            (KeyCode::Down, None) if count > 0 => self.entry = Some(0),
            (KeyCode::Down, Some(at)) => self.entry = Some((at + 1).min(count.saturating_sub(1))),
            (KeyCode::Up, Some(0)) => self.entry = None,
            (KeyCode::Up, Some(at)) => self.entry = Some(at - 1),
            (KeyCode::Esc, Some(_)) => self.entry = None,
            (KeyCode::Enter, Some(at)) => {
                let click = entries(self).into_iter().nth(at)?.click;
                return Some(self.click(click));
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    pub(super) fn click(&mut self, click: Click) -> Vec<Effect> {
        match click {
            Click::Key(code) => {
                let letter = matches!(code, KeyCode::Char(c) if c.is_alphabetic());
                let held = if letter {
                    KeyModifiers::ALT
                } else {
                    KeyModifiers::NONE
                };
                self.key(KeyEvent::new(code, held))
            }
            Click::Act(name) => self.act(name, ""),
            Click::Picker => {
                self.picker("");
                Vec::new()
            }
            Click::Ctrl(c) => self.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)),
            Click::View(view) => {
                self.overlay = None;
                self.show(view);
                self.notice = None;
                Vec::new()
            }
            Click::Tile(at) => {
                self.tile = Some(at.min(self.agents.len().saturating_sub(1)));
                self.entry = None;
                Vec::new()
            }
            Click::Open(at) => {
                self.tile = Some(at.min(self.agents.len().saturating_sub(1)));
                self.entry = None;
                self.lounge_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))
                    .unwrap_or_default()
            }
            Click::Entry(at) => match entries(self).into_iter().nth(at) {
                Some(entry) => {
                    self.entry = Some(at);
                    self.click(entry.click)
                }
                None => Vec::new(),
            },
            Click::Row(at) => {
                match self.view {
                    View::Memory => self.memory.pick(at),
                    View::Runs => {
                        let last = runs::listed(self, "").len().saturating_sub(1);
                        self.run_index = at.min(last);
                    }
                    View::Team => self.team_index = at.min(self.agents.len()),
                    View::Work => {}
                }
                Vec::new()
            }
            Click::Mode(at) => {
                let mode = super::memory::MODES[at.min(super::memory::MODES.len() - 1)].0;
                match self.memory.go(mode) {
                    super::memory::Key::Ask(ask) => vec![Effect::Memory(ask)],
                    _ => Vec::new(),
                }
            }
            Click::Run(run) => self.open(run, false),
            Click::Decide(operation, at) => self.inline_click(Asked::Approval(operation), at),
            Click::Follow(run, at) => self.inline_click(Asked::Report(run), at),
            Click::Busy(run, at) => self.inline_click(Asked::Busy(run), at),
            Click::Keep(run, at) => self.after_task(run, at),
            Click::Review(run) => self.review(run),
            Click::Choose(at) => self.review_choose(at),
            Click::Answer(operation) => {
                self.overlay = Some(Overlay::Question(operation, 0));
                Vec::new()
            }
        }
    }
}
