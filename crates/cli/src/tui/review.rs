use super::{
    app::{App, Click, Effect, Overlay},
    changes::PICK,
    inline::{self, Hit},
    receipt,
    theme::{Theme, wrap},
};
use crate::{control, output::visible};
use protocol::{
    AgentName, CheckResult, DraftFile, DraftState, DraftView, Ending, FileChange, LOOK_AGAIN,
    RunId, RunView, UndoView,
};
use ratatui::{
    crossterm::event::KeyCode,
    style::Style,
    text::{Line, Span},
};

pub(super) const REVIEW: &str = "Review changes";

fn keys(view: &DraftView) -> &'static str {
    match receipt::pickable(view).is_empty() {
        true => "d details    left/right choose    enter    esc later",
        false => "up/down pick    d details    left/right choose    enter    esc later",
    }
}

#[derive(Debug)]
pub(super) struct Review {
    run: RunId,
    view: Option<Box<DraftView>>,
    chosen: Option<usize>,
    page: Option<usize>,
    skip: usize,
    picked: Option<usize>,
    everything: bool,
}

impl Review {
    pub(super) fn run(&self) -> RunId {
        self.run
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Apply,
    Anyway,
    Look,
    Ask,
    Discard,
    Redo,
    Keep,
    Unfinished,
}

fn warned(view: &DraftView) -> bool {
    view.check
        .as_ref()
        .is_some_and(|check| check.result != CheckResult::Passed)
}

fn conflicted(view: &DraftView) -> bool {
    view.files.iter().any(|file| file.conflict.is_some())
}

fn offered(view: &DraftView) -> &'static [Button] {
    use Button::{Anyway, Apply, Ask, Discard, Keep, Look, Redo, Unfinished};
    match view.state {
        DraftState::Open if conflicted(view) => &[Look, Redo, Keep, Discard],
        DraftState::Open if view.partial => &[Look, Ask, Unfinished, Discard],
        DraftState::Open if warned(view) => &[Look, Ask, Anyway, Discard],
        DraftState::Open => &[Look, Apply, Ask, Discard],
        DraftState::Applied | DraftState::Undone | DraftState::Discarded => &[Look],
    }
}

fn label(button: Button, agent: &AgentName) -> String {
    match button {
        Button::Apply => "Apply".to_owned(),
        Button::Anyway => "Apply anyway".to_owned(),
        Button::Look => "Look".to_owned(),
        Button::Ask => "Ask for changes".to_owned(),
        Button::Discard => "Discard".to_owned(),
        Button::Redo => format!("Discard and let @{agent} redo it"),
        Button::Keep => "Keep mine".to_owned(),
        Button::Unfinished => "Apply unfinished".to_owned(),
    }
}

impl App {
    fn known(&self, run: RunId) -> Option<&RunView> {
        self.runs
            .iter()
            .chain(self.attention.reviews())
            .chain(self.attention.interrupted())
            .find(|known| known.id == run)
    }

    pub(super) fn review(&mut self, run: RunId) -> Vec<Effect> {
        if let Some(Overlay::Task(page)) = self.overlay.take() {
            self.keep_under(page);
        }
        self.overlay = Some(Overlay::Review(Box::new(Review {
            run,
            view: None,
            chosen: None,
            page: None,
            skip: 0,
            picked: None,
            everything: false,
        })));
        vec![Effect::Draft(run)]
    }

    pub(super) fn drafted(&mut self, run: RunId, view: DraftView) {
        if let Some(Overlay::Review(review)) = &mut self.overlay
            && review.run == run
        {
            review.view = Some(Box::new(view));
            review.picked = None;
        }
    }

    pub(super) fn review_choose(&mut self, at: usize) -> Vec<Effect> {
        match self.overlay.take() {
            Some(Overlay::Review(mut review)) => {
                review.chosen = Some(at);
                self.review_key(review, KeyCode::Enter)
            }
            other => {
                self.overlay = other;
                Vec::new()
            }
        }
    }

    pub(super) fn review_key(&mut self, mut review: Box<Review>, code: KeyCode) -> Vec<Effect> {
        let Some(view) = &review.view else {
            match code {
                KeyCode::Esc => self.uncover(),
                _ => self.overlay = Some(Overlay::Review(review)),
            }
            return Vec::new();
        };
        let (files, buttons) = (view.files.len(), offered(view));
        let output = view.output.is_some();
        if let Some(page) = review.page {
            let last = files.saturating_sub(usize::from(!output));
            match code {
                KeyCode::Esc => review.page = None,
                KeyCode::Left => (review.page, review.skip) = (Some(page.saturating_sub(1)), 0),
                KeyCode::Right => (review.page, review.skip) = (Some((page + 1).min(last)), 0),
                KeyCode::Char('o') if output => (review.page, review.skip) = (Some(files), 0),
                KeyCode::Up => review.skip = review.skip.saturating_sub(1),
                KeyCode::PageUp => review.skip = review.skip.saturating_sub(8),
                KeyCode::Down => review.skip = (review.skip + 1).min(self.furthest.get()),
                KeyCode::PageDown => review.skip = (review.skip + 8).min(self.furthest.get()),
                _ => {}
            }
            self.overlay = Some(Overlay::Review(review));
            return Vec::new();
        }
        if review.everything {
            match code {
                KeyCode::Esc | KeyCode::Char('d') => {
                    (review.everything, review.skip) = (false, 0);
                }
                KeyCode::Up => review.skip = review.skip.saturating_sub(1),
                KeyCode::PageUp => review.skip = review.skip.saturating_sub(8),
                KeyCode::Down => review.skip = (review.skip + 1).min(self.furthest.get()),
                KeyCode::PageDown => review.skip = (review.skip + 8).min(self.furthest.get()),
                _ => {}
            }
            self.overlay = Some(Overlay::Review(review));
            return Vec::new();
        }
        let last = receipt::pickable(view).len().checked_sub(1);
        let next = buttons.len().saturating_sub(1);
        match code {
            KeyCode::Char('d') => (review.everything, review.skip) = (true, 0),
            KeyCode::Up => {
                review.picked = last.map(|_| review.picked.map_or(0, |at| at.saturating_sub(1)));
            }
            KeyCode::Down => {
                review.picked = last.map(|last| review.picked.map_or(0, |at| (at + 1).min(last)));
            }
            KeyCode::Esc => {
                self.uncover();
                return Vec::new();
            }
            KeyCode::Left => {
                review.chosen = Some(review.chosen.map_or(0, |at| at.saturating_sub(1)));
            }
            KeyCode::Right => {
                review.chosen = Some(review.chosen.map_or(0, |at| (at + 1).min(next)));
            }
            KeyCode::Enter => match review.chosen.and_then(|at| buttons.get(at)) {
                Some(button) => return self.decide_review(review, *button),
                None => self.notice = Some(PICK.to_owned()),
            },
            _ => {}
        }
        self.overlay = Some(Overlay::Review(review));
        Vec::new()
    }

    fn decide_review(&mut self, mut review: Box<Review>, button: Button) -> Vec<Effect> {
        let run = review.run;
        if button == Button::Look {
            (review.page, review.skip) = (Some(0), 0);
            self.overlay = Some(Overlay::Review(review));
            return Vec::new();
        }
        self.uncover();
        let partial = review.view.as_ref().is_some_and(|view| view.partial);
        self.applying_passed = review
            .view
            .as_ref()
            .and_then(|view| view.check.as_ref())
            .is_some_and(|check| check.result == CheckResult::Passed);
        match button {
            Button::Apply | Button::Anyway => vec![Effect::Apply(run, false, false)],
            Button::Keep if partial => self.ask_unfinished(run, true),
            Button::Unfinished => self.ask_unfinished(run, false),
            Button::Keep => vec![Effect::Apply(run, true, false)],
            Button::Discard => vec![Effect::Discard(run, None)],
            Button::Redo => {
                let task = review.view.as_ref().map(|view| view.task.clone());
                let again = self.known(run).map(|known| known.agent.clone()).zip(task);
                vec![Effect::Discard(run, again)]
            }
            Button::Ask => {
                let agent = self.known(run).map(|known| known.agent.clone());
                let effects = match agent {
                    Some(agent) if agent != self.selected => self.select(agent),
                    _ => Vec::new(),
                };
                self.notice = Some(
                    "type what to change; these changes wait until you apply or discard them"
                        .to_owned(),
                );
                effects
            }
            Button::Look => Vec::new(),
        }
    }

    pub(super) fn applied(&mut self, run: RunId, view: UndoView) -> Vec<Effect> {
        if view.undone.is_empty() && view.left.iter().any(|left| left.why == LOOK_AGAIN) {
            self.notice = Some("your files changed after you looked; look again".to_owned());
            return self.review(run);
        }
        if view.left.is_empty() {
            let files = match view.undone.len() {
                1 => "1 file".to_owned(),
                n => format!("{n} files"),
            };
            let passed = if std::mem::take(&mut self.applying_passed) {
                " · check passed"
            } else {
                ""
            };
            self.notice = Some(format!("applied {files}{passed}"));
        } else {
            self.overlay = Some(Overlay::Applied(Box::new(view)));
        }
        Vec::new()
    }

    pub(super) fn discarded(&mut self, again: Option<(AgentName, String)>) -> Vec<Effect> {
        let Some((agent, task)) = again else {
            self.notice = Some("discarded; your files are as they were".to_owned());
            return Vec::new();
        };
        self.send_again(agent, &task)
    }
}

fn mark(file: &DraftFile) -> &'static str {
    match file.change {
        FileChange::Added => "A",
        FileChange::Modified => "M",
        FileChange::Deleted => "D",
    }
}

fn size(theme: &Theme, file: &DraftFile) -> String {
    let minus = if theme.unicode { "−" } else { "-" };
    match (file.added, file.removed) {
        (0, 0) => String::new(),
        (added, 0) => format!("+{added}"),
        (0, removed) => format!("{minus}{removed}"),
        (added, removed) => format!("+{added} {minus}{removed}"),
    }
}

fn standing(view: &DraftView) -> String {
    match view.state {
        DraftState::Applied => "Applied",
        DraftState::Undone => "Undone",
        DraftState::Discarded => "Discarded",
        DraftState::Open if conflicted(view) => "You changed the same lines",
        DraftState::Open if view.partial => "Stopped part way",
        DraftState::Open => return view.verdict.clone().unwrap_or_default(),
    }
    .to_owned()
}

fn filled(text: &str, width: usize, style: Style) -> impl Iterator<Item = Line<'static>> {
    wrap(&visible(text), width)
        .into_iter()
        .map(move |line| Line::styled(line, style))
}

fn summary(
    theme: &Theme,
    (view, skipped): (&DraftView, bool),
    known: Option<&RunView>,
    picked: Option<usize>,
    width: usize,
    room: usize,
) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if let Some(known) = known {
        let task = view.task.lines().next().unwrap_or_default();
        lines.extend(filled(
            &format!("@{} {} {task}", known.agent, theme.glyphs.sep),
            width,
            theme.accent,
        ));
    }
    let head = standing(view);
    let passed = view.ending == Some(Ending::Passed)
        && view.check.as_ref().is_none_or(|c| c.untested.is_empty());
    let style = if passed {
        theme.accent
    } else {
        theme.attention
    };
    lines.extend(filled(&head, width, style));
    if let Some(told) = &view.interrupted {
        lines.extend(filled(told, width, theme.attention));
    }
    if let Some(check) = view
        .check
        .as_ref()
        .filter(|check| warned(view) && !head.contains(&check.said))
    {
        let said = format!("{} {}", theme.glyphs.alert, check.said);
        lines.extend(filled(&said, width, theme.attention));
    }
    lines.push(Line::default());
    let tail = 2 + wrap(keys(view), width).len();
    let mut notes = Vec::new();
    if skipped {
        let why = "Waiting for you: part of this was done by a task that stopped.";
        notes.extend(filled(why, width, theme.attention));
    }
    for file in &view.files {
        if let Some(why) = &file.conflict {
            let said = format!("{}: {why}", file.path);
            notes.extend(filled(&said, width, theme.attention));
        } else if file.merged {
            let said = format!("{}: you changed it too; both are kept", file.path);
            notes.extend(filled(&said, width, theme.muted));
        }
        if let Some(risk) = &file.risk {
            let said = format!("{}: look closely, {risk}", file.path);
            notes.extend(filled(&said, width, theme.error));
        }
    }
    if view.state == DraftState::Open
        && conflicted(view)
        && view.files.iter().any(|file| file.conflict.is_none())
    {
        let said = "Keep mine applies only the other files, untested without these.";
        notes.extend(filled(said, width, theme.attention));
    }
    let mut below = Vec::new();
    let proofs = &view.receipt.proofs;
    let check = match &view.check {
        Some(check)
            if !warned(view)
                && !head.contains(&check.said)
                && !proofs.iter().any(|p| p.command == check.command) =>
        {
            check.said.clone()
        }
        None if !head.contains("no test was run") => "no test was run on it".to_owned(),
        _ => String::new(),
    };
    if !check.is_empty() {
        below.extend(filled(&format!("Check  {check}"), width, theme.muted));
    }
    for case in view.check.iter().flat_map(|check| &check.cases) {
        below.extend(filled(&format!("Tried  {case}"), width, theme.muted));
    }
    if let Some(known) = known.filter(|_| proofs.is_empty() && view.receipt.older == 0) {
        below.extend(filled(&known.ran_line(), width, theme.muted));
    } else if let Some(known) = known {
        for sent in &known.web {
            below.extend(filled(sent, width, theme.muted));
        }
    }
    let free = room.saturating_sub(lines.len() + notes.len() + below.len() + tail);
    let (full, short) = receipt::heights(theme, view, picked, width);
    let listed = match free.saturating_sub(full + 2) {
        spare @ 3.. => spare,
        _ if free >= short + 5 => 3,
        _ if free >= short + 3 => 1,
        _ => 0,
    };
    for file in view.files.iter().take(listed) {
        let row = format!("  {}  {}   {}", mark(file), file.path, size(theme, file));
        lines.extend(filled(&row, width, Style::new()));
    }
    if view.files.len() > listed {
        let more = match (listed, view.files.len()) {
            (0, 1) => "  1 file changed".to_owned(),
            (0, all) => format!("  {all} files changed"),
            (_, all) => format!("  and {} more", all - listed),
        };
        lines.push(Line::styled(more, theme.muted));
    }
    lines.extend(notes);
    if listed > 0 {
        lines.push(Line::default());
    }
    let room = room.saturating_sub(lines.len() + below.len() + tail);
    lines.extend(receipt::sections(theme, view, picked, width, room));
    lines.extend(below);
    lines
}

fn looked(theme: &Theme, view: &DraftView, page: usize, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    let Some(file) = view.files.get(page) else {
        lines.push(Line::styled("LAST TEST RUN", theme.muted));
        for line in view.output.as_deref().unwrap_or_default().lines() {
            lines.extend(filled(line, width, Style::new()));
        }
        return lines;
    };
    let title = format!("{}  ({} of {})", file.path, page + 1, view.files.len());
    lines.extend(filled(&title, width, theme.accent));
    lines.extend(marked(theme, &file.diff, width));
    lines
}

pub(super) fn marked(theme: &Theme, diff: &str, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for line in diff.lines() {
        let style = match line.chars().next() {
            Some('+') => theme.accent,
            Some('-') => theme.error,
            _ => theme.muted,
        };
        lines.extend(filled(line, width, style));
    }
    lines
}

pub(super) fn draw(
    app: &App,
    theme: &Theme,
    review: &Review,
    width: usize,
    room: usize,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let Some(view) = &review.view else {
        let waiting = Line::styled("Checking your files...", theme.muted);
        return (vec![waiting], Vec::new());
    };
    let known = app.known(review.run);
    if review.everything {
        let mut lines = receipt::details(theme, view, review.picked, width);
        let shown = room.saturating_sub(2).max(1);
        let furthest = lines.len().saturating_sub(shown);
        app.furthest.set(furthest);
        lines.drain(..review.skip.min(furthest));
        lines.truncate(shown);
        lines.push(Line::default());
        lines.push(Line::styled("up/down scroll    esc back", theme.muted));
        return (lines, Vec::new());
    }
    if let Some(page) = review.page {
        let mut lines = looked(theme, view, page, width);
        let shown = room.saturating_sub(3).max(1);
        let furthest = lines.len().saturating_sub(shown);
        app.furthest.set(furthest);
        lines.drain(..review.skip.min(furthest));
        lines.truncate(shown);
        lines.push(Line::default());
        let output = if view.output.is_some() {
            "    o output"
        } else {
            ""
        };
        let keys = format!("left/right files{output}    up/down scroll    esc back");
        lines.push(Line::styled(keys, theme.muted));
        return (lines, Vec::new());
    }
    let skipped = view.continued && app.edit_mode().ends_with("writes without review");
    let mut lines = summary(theme, (view, skipped), known, review.picked, width, room);
    lines.push(Line::default());
    let agent = known.map_or(&app.selected, |known| &known.agent);
    let names: Vec<String> = offered(view).iter().map(|b| label(*b, agent)).collect();
    lines.extend(filled(keys(view), width, theme.muted));
    let (row, hits) = inline::buttons(theme, &names, review.chosen, usize::MAX, Click::Choose);
    lines.extend(row);
    (lines, hits)
}

pub(super) fn carried(theme: &Theme, view: &UndoView, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    if !view.undone.is_empty() {
        lines.push(Line::styled("APPLIED", theme.muted));
        for path in &view.undone {
            let text = format!("{} {path}", theme.glyphs.done);
            lines.extend(filled(&text, width, theme.accent));
        }
        lines.push(Line::default());
    }
    lines.push(Line::styled("NOT APPLIED", theme.muted));
    for left in &view.left {
        let text = format!("{} {}: {}", theme.glyphs.alert, left.path, left.why);
        lines.extend(filled(&text, width, theme.attention));
    }
    if !view.undone.is_empty() {
        lines.extend(filled(control::ALONE, width, theme.attention));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled("esc back", theme.muted)));
    lines
}
