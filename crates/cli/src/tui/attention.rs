//! What needs the user and what happened while they were away, from the daemon's records.

use super::{
    app::{App, unfinished},
    changes,
    permissions::explained,
    theme::{Theme, fit, window, wrap},
};
use protocol::{
    ActivityItem, ActivityKind, ActivityView, ApprovalKind, ApprovalView, BrokenView, Decision,
    EventCursor, ObjectiveStop, OperationId, RunId, StoppedView, WorkspaceId, state::RunState,
};
use ratatui::{
    crossterm::event::KeyCode,
    style::Style,
    text::{Line, Span},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

const FILE: &str = "seen.json";
const LATER: &str = "later.json";
const GROUPED: usize = 3;

#[derive(Debug, Default)]
pub(super) struct Attention {
    /// Where this client stopped reading last time.
    pub since: Option<EventCursor>,
    pub activity: Option<ActivityView>,
    /// The news has been looked at.
    pub read: bool,
    later: BTreeSet<String>,
    kept: Option<(PathBuf, String)>,
}

impl Attention {
    pub(super) fn since(&self) -> EventCursor {
        self.since.unwrap_or(EventCursor::START)
    }

    /// News is what happened before this client opened; later events were watched live.
    pub(super) fn apply(&mut self, mut latest: Option<ActivityView>) {
        if let (Some(old), Some(new)) = (self.activity.take(), &mut latest) {
            new.items = old.items;
        }
        self.activity = latest;
        self.later = self.stored().remove(&self.place()).unwrap_or_default();
        if self.activity.is_some() {
            let open: BTreeSet<String> = self
                .every()
                .into_iter()
                .map(|(_, needed)| self.key(needed))
                .collect();
            if self.later.iter().any(|key| !open.contains(key)) {
                self.later.retain(|key| open.contains(key));
                self.keep();
            }
        }
    }

    fn place(&self) -> String {
        self.kept
            .as_ref()
            .map_or_else(String::new, |(_, workspace)| workspace.clone())
    }

    fn stored(&self) -> BTreeMap<String, BTreeSet<String>> {
        self.kept
            .as_ref()
            .and_then(|(data, _)| std::fs::read(data.join(LATER)).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn keep(&self) {
        let Some((data, workspace)) = &self.kept else {
            return;
        };
        let mut stored = self.stored();
        stored.insert(workspace.clone(), self.later.clone());
        if let Ok(bytes) = serde_json::to_vec(&stored) {
            let _ = std::fs::write(data.join(LATER), bytes);
        }
    }

    pub(super) fn postpone(&mut self, needed: Needed) {
        let key = self.key(needed);
        self.later = self
            .stored()
            .remove(&self.place())
            .unwrap_or(self.later.clone());
        if !self.later.remove(&key) {
            self.later.insert(key);
        }
        self.keep();
    }

    fn key(&self, needed: Needed) -> String {
        match needed {
            Needed::Answer(operation) => operation.to_string(),
            Needed::Decide(run) => {
                let stop = self.stopped().iter().find(|held| held.run == run);
                let (stop, episode) =
                    stop.map_or(("", 0), |held| (briefly(held.stop), held.episode));
                format!("{run} {episode} {stop}")
            }
            Needed::Review(run) => format!("{run} review"),
            Needed::Broke(run) => {
                let held = self.broken().iter().find(|held| held.run == run);
                format!("{run} broke {}", held.map_or(0, |held| held.broken))
            }
        }
    }

    pub(super) fn postponed(&self, needed: Needed) -> bool {
        self.later.contains(&self.key(needed))
    }

    fn every(&self) -> Vec<(protocol::AgentName, Needed)> {
        let approvals = self
            .approvals()
            .iter()
            .map(|a| (a.agent.clone(), Needed::Answer(a.operation)));
        let stopped = self
            .stopped()
            .iter()
            .map(|held| (held.agent.clone(), Needed::Decide(held.run)));
        let broken = self
            .broken()
            .iter()
            .map(|held| (held.agent.clone(), Needed::Broke(held.run)));
        let reviews = self
            .interrupted()
            .iter()
            .chain(self.reviews())
            .map(|run| (run.agent.clone(), Needed::Review(run.id)));
        approvals
            .chain(stopped)
            .chain(broken)
            .chain(reviews)
            .collect()
    }

    fn pressing(&self) -> Vec<(protocol::AgentName, Needed)> {
        let mut pressing = self.every();
        pressing.retain(|(_, needed)| !self.postponed(*needed));
        pressing
    }

    pub(super) fn approvals(&self) -> &[ApprovalView] {
        self.activity.as_ref().map_or(&[], |a| &a.approvals)
    }

    pub(super) fn reviews(&self) -> &[protocol::RunView] {
        self.activity.as_ref().map_or(&[], |a| &a.reviews)
    }

    pub(super) fn interrupted(&self) -> &[protocol::RunView] {
        self.activity.as_ref().map_or(&[], |a| &a.interrupted)
    }

    pub(super) fn approval(&self, operation: OperationId) -> Option<&ApprovalView> {
        self.approvals().iter().find(|a| a.operation == operation)
    }

    pub(super) fn proposals(&self) -> u32 {
        self.activity.as_ref().map_or(0, |a| a.proposals)
    }

    pub(super) fn items(&self) -> &[protocol::ActivityItem] {
        self.activity.as_ref().map_or(&[], |a| &a.items)
    }

    pub(super) fn load(&mut self, data: &Path, workspace: WorkspaceId) {
        self.kept = Some((data.to_owned(), workspace.to_string()));
        self.since = read(data)
            .get(&workspace.to_string())
            .copied()
            .map(EventCursor);
    }

    /// Remembers that everything shown so far has been seen.
    pub(super) fn save(&self, data: &Path, workspace: WorkspaceId) -> io::Result<()> {
        let Some(activity) = &self.activity else {
            return Ok(());
        };
        let mut seen = read(data);
        seen.insert(workspace.to_string(), activity.cursor.0);
        std::fs::write(data.join(FILE), serde_json::to_vec(&seen)?)
    }

    pub(super) fn only_review(&self, run: RunId) -> bool {
        matches!(self.pressing().as_slice(), [(_, Needed::Review(held))] if *held == run)
    }

    /// One line for the status row, most urgent first.
    pub(super) fn headline(&self, sep: &str, quiet: bool) -> Option<String> {
        match self.pressing().as_slice() {
            [] if self.read => None,
            [] => {
                let news = self
                    .items()
                    .iter()
                    .filter(|item| !quiet || item.kind == ActivityKind::Failed)
                    .count();
                let what = match news {
                    0 => return None,
                    1 => "1 update".to_owned(),
                    n => format!("{n} updates"),
                };
                Some(format!("{what} while you were away {sep} /activity"))
            }
            [(agent, Needed::Answer(_))] => {
                Some(format!("@{agent} needs your answer {sep} ctrl+a"))
            }
            [(agent, Needed::Decide(_))] => Some(format!("@{agent}'s goal stopped {sep} ctrl+a")),
            [(agent, Needed::Broke(_))] => {
                Some(format!("@{agent}'s answer is no longer true {sep} ctrl+a"))
            }
            [(agent, Needed::Review(run))] => {
                let half = self.interrupted().iter().any(|held| held.id == *run);
                let what = match half {
                    true => "stopped half way through a change",
                    false => "has changes to review",
                };
                Some(format!("@{agent} {what} {sep} ctrl+a"))
            }
            several => Some(format!("{} things need you {sep} /activity", several.len())),
        }
    }

    pub(super) fn broken(&self) -> &[BrokenView] {
        self.activity.as_ref().map_or(&[], |a| &a.broken)
    }

    pub(super) fn stopped(&self) -> &[StoppedView] {
        self.activity.as_ref().map_or(&[], |a| &a.stopped)
    }

    pub(super) fn waits_on(&self, agent: &protocol::AgentName) -> bool {
        self.pressing().iter().any(|(asking, _)| asking == agent)
    }

    pub(super) fn needs(&self) -> usize {
        self.pressing().len()
    }
}

/// A missing or damaged file only means nothing is reported as new.
fn read(data: &Path) -> BTreeMap<String, i64> {
    std::fs::read(data.join(FILE))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Only these keys answer; Enter and pasted text never approve anything.
pub(super) fn answer(approval: &ApprovalView, code: KeyCode, shown: bool) -> Option<Decision> {
    match (approval.kind, code) {
        (ApprovalKind::Permission, KeyCode::Char('o' | 'a')) if !shown => None,
        (ApprovalKind::Permission, KeyCode::Char('a')) if approval.once_only() => None,
        (ApprovalKind::Permission, KeyCode::Char('a'))
            if approval.edit.is_some() || super::inline::opens(approval) =>
        {
            Some(Decision::AllowTask)
        }
        (ApprovalKind::Permission, KeyCode::Char('o')) => Some(Decision::AllowOnce),
        (ApprovalKind::Permission, KeyCode::Char('a')) => Some(Decision::AllowAlways),
        (ApprovalKind::Permission, KeyCode::Char('d')) => Some(Decision::Deny),
        (ApprovalKind::Outcome, KeyCode::Char('y')) => Some(Decision::Happened),
        (ApprovalKind::Outcome, KeyCode::Char('n')) => Some(Decision::DidNotHappen),
        _ => None,
    }
}

pub(super) fn question(
    app: &App,
    theme: &Theme,
    width: usize,
    operation: OperationId,
) -> Vec<Line<'static>> {
    let Some(approval) = app.attention.approval(operation) else {
        return vec![Line::styled("nothing is waiting for you", theme.muted)];
    };
    if let (Some(edit), ApprovalKind::Permission) = (&approval.edit, approval.kind) {
        let mut lines = changes::asked(app, theme, approval, edit, width, false);
        if let Some(run) = app.runs.iter().find(|r| r.id == approval.run) {
            let task = format!("for: {}", run.input);
            lines.push(Line::styled(
                fit(&task, width, theme.glyphs.ellipsis),
                theme.muted,
            ));
        }
        lines.push(Line::default());
        match app.diff_of(operation) {
            Some(view) => lines.extend(changes::diff(theme, view, width)),
            None => lines.push(Line::styled("getting the change to show you", theme.muted)),
        }
        return lines;
    }
    let what = match approval.kind {
        ApprovalKind::Permission => {
            let (name, about) = explained(&approval.tool);
            let about = match &approval.folder {
                Some(_) => "This is outside this project.",
                None => about,
            };
            format!(
                "@{} wants to: {}\n{about}",
                approval.agent,
                name.to_lowercase()
            )
        }
        ApprovalKind::Outcome => format!(
            "This action may already have happened: @{} {}\nCheck before answering.",
            approval.agent, approval.tool
        ),
    };
    let task = app
        .runs
        .iter()
        .find(|r| r.id == approval.run)
        .map_or_else(String::new, |r| format!("\nfor: {}", r.input));
    let mut lines: Vec<Line<'static>> = wrap(&format!("{what}{task}"), width)
        .into_iter()
        .map(|l| Line::styled(l, theme.attention))
        .collect();
    if approval.exposed {
        let why = wrap(super::inline::EXPOSED, width);
        lines.extend(why.into_iter().map(|l| Line::styled(l, theme.attention)));
    }
    lines.push(Line::default());
    // Shown whole: nobody should approve arguments they cannot read.
    lines.extend(
        readable(&approval.arguments)
            .iter()
            .flat_map(|l| wrap(l, width))
            .map(Line::from),
    );
    lines
}

pub(super) fn under(app: &App, mut id: RunId, root: RunId) -> bool {
    for _ in 0..app.runs.len().min(16) + 1 {
        if id == root {
            return true;
        }
        match app.runs.iter().find(|r| r.id == id).and_then(|r| r.parent) {
            Some(parent) => id = parent,
            None => return false,
        }
    }
    false
}

pub(super) fn readable(arguments: &str) -> Vec<String> {
    match serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(arguments) {
        Ok(fields) => fields
            .iter()
            .filter(|(name, _)| *name != "packages")
            .map(|(name, value)| match value.as_str() {
                Some(text) => format!("{name}: {text}"),
                None => format!("{name}: {value}"),
            })
            .collect(),
        Err(_) => vec![arguments.to_owned()],
    }
}

fn described(kind: ActivityKind) -> &'static str {
    match kind {
        ActivityKind::Completed => "finished",
        ActivityKind::Failed => "failed",
        ActivityKind::Recovered => "went on after an interruption",
        ActivityKind::Repaired => "redid part of it after something changed",
        ActivityKind::Waiting => "needs you",
    }
}

/// What happened since the last visit, attention first.
pub(super) fn needed(app: &App) -> Vec<(String, Needed)> {
    let mut all = listed(app);
    all.retain(|(_, needed)| !app.attention.postponed(*needed));
    all
}

pub(super) fn postponed(app: &App) -> Vec<(String, Needed)> {
    let mut all = listed(app);
    all.retain(|(_, needed)| app.attention.postponed(*needed));
    all
}

fn listed(app: &App) -> Vec<(String, Needed)> {
    let approvals = app.attention.approvals().iter().map(|approval| {
        let what = match &approval.edit {
            Some(edit) if edit.creates => format!("create {}", edit.path),
            Some(edit) => format!("edit {}", edit.path),
            None => explained(&approval.tool).0.to_lowercase(),
        };
        let task = app
            .runs
            .iter()
            .find(|run| run.id == approval.run)
            .and_then(|run| run.input.lines().next())
            .map_or_else(String::new, |task| format!(": {task}"));
        let label = format!("@{} needs your answer to {what}{task}", approval.agent);
        (label, Needed::Answer(approval.operation))
    });
    let stopped = app.attention.stopped().iter().map(|held| {
        let label = format!("@{} {}: {}", held.agent, briefly(held.stop), held.goal);
        (label, Needed::Decide(held.run))
    });
    let broken = app.attention.broken().iter().map(|held| {
        let label = format!("@{} no longer true: {}", held.agent, held.input);
        (label, Needed::Broke(held.run))
    });
    let interrupted = app.attention.interrupted().iter().map(|run| {
        let task = run.input.lines().next().unwrap_or_default();
        let label = format!("@{} stopped half way through a change: {task}", run.agent);
        (label, Needed::Review(run.id))
    });
    let reviews = app.attention.reviews().iter().map(|run| {
        let task = run.input.lines().next().unwrap_or_default();
        let label = format!("@{} changes to review: {task}", run.agent);
        (label, Needed::Review(run.id))
    });
    approvals
        .chain(stopped)
        .chain(broken)
        .chain(interrupted)
        .chain(reviews)
        .collect()
}

pub(super) const fn briefly(stop: ObjectiveStop) -> &'static str {
    match stop {
        ObjectiveStop::Budget => "reached its limit",
        ObjectiveStop::Deadline => "passed its deadline",
        ObjectiveStop::Stalled => "stopped progressing",
        ObjectiveStop::Unavailable => "cannot reach its model",
        ObjectiveStop::Paused => "is paused",
    }
}

#[derive(Clone, Copy)]
pub(super) enum Needed {
    Answer(OperationId),
    Decide(RunId),
    Broke(RunId),
    Review(RunId),
}

pub(super) struct News {
    pub at: usize,
    pub runs: Vec<RunId>,
}

pub(super) fn news(items: &[ActivityItem]) -> Vec<News> {
    let alike = |a: &ActivityItem, b: &ActivityItem| a.kind == b.kind && a.run.agent == b.run.agent;
    let mut groups: Vec<News> = Vec::new();
    for (at, item) in items.iter().enumerate() {
        let group = |other: &&ActivityItem| alike(other, item);
        if items.iter().filter(group).count() < GROUPED {
            groups.push(News {
                at,
                runs: vec![item.run.id],
            });
        } else if !items[..at].iter().any(|other| alike(other, item)) {
            groups.push(News {
                at,
                runs: items.iter().filter(group).map(|i| i.run.id).collect(),
            });
        }
    }
    groups
}

pub(super) fn away(
    app: &App,
    theme: &Theme,
    width: usize,
    limit: usize,
    chosen: Option<usize>,
) -> Vec<Line<'static>> {
    let items = app.attention.items();
    if items.is_empty() {
        return Vec::new();
    }
    let groups = news(items);
    let mut lines = vec![Line::styled("WHILE YOU WERE AWAY", theme.muted)];
    let range = window(
        chosen.filter(|at| *at < groups.len()).unwrap_or(0),
        groups.len(),
        limit.max(1),
    );
    lines.extend(range.map(|position| {
        let group = &groups[position];
        let item = &items[group.at];
        let mark = match chosen {
            Some(at) if at == position => format!("{} ", theme.glyphs.pointer),
            Some(_) => "  ".to_owned(),
            None => String::new(),
        };
        let style = match item.kind {
            ActivityKind::Completed => theme.accent,
            ActivityKind::Failed | ActivityKind::Waiting => theme.attention,
            ActivityKind::Recovered | ActivityKind::Repaired => theme.muted,
        };
        let more = match group.runs.len() {
            1 => item.run.input.clone(),
            n => format!("{n} tasks, latest: {}", item.run.input),
        };
        let text = format!(
            "{mark}@{} {} {} {more}",
            item.run.agent,
            described(item.kind),
            theme.glyphs.sep,
        );
        Line::styled(fit(&text, width, theme.glyphs.ellipsis), style)
    }));
    if let Some(more) = groups.len().checked_sub(limit).filter(|n| *n > 0) {
        lines.push(Line::styled(format!("and {more} more"), theme.muted));
    }
    lines
}

/// Who is doing what under one task: the runs it delegated, and theirs.
pub(super) fn tree(app: &App, theme: &Theme, root: RunId, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    branch(app, theme, root, 1, width, &mut lines);
    lines
}

fn branch(
    app: &App,
    theme: &Theme,
    parent: RunId,
    depth: usize,
    width: usize,
    lines: &mut Vec<Line<'static>>,
) {
    let children = super::sidebar::helpers(app, parent);
    let ascii = theme.glyphs.sep == "-";
    for (position, child) in children.iter().enumerate() {
        let last = position + 1 == children.len();
        let elbow = match (ascii, last) {
            (true, _) => "|- ",
            (false, true) => "└─ ",
            (false, false) => "├─ ",
        };
        let state = match (child.status, child.waiting.as_deref()) {
            (status, Some(reason)) if unfinished(status) => reason,
            (RunState::Queued, _) => "queued",
            (RunState::Running, _) => "working",
            (RunState::Waiting, _) => "waiting",
            (RunState::Completed, _) if super::tasks::undone(child) => "undone",
            (RunState::Completed, _) => "done",
            (RunState::Failed, _) => "failed",
            (RunState::Cancelled, _) => "stopped",
        };
        let lead = format!("{}{elbow}", "  ".repeat(depth));
        let name = format!("@{} ", child.agent);
        let (symbol, tone) = super::sidebar::helper_mark(app, theme, child, position);
        let tail = format!(" {} {state}", theme.glyphs.sep);
        let mut spans = vec![
            Span::styled(lead, theme.muted),
            Span::styled(format!("{symbol} "), tone),
        ];
        if let Some(face) = app.face(theme, &child.agent) {
            spans.extend([face, Span::raw(" ")]);
        }
        spans.push(Span::styled(name, theme.muted));
        let taken: usize = spans.iter().map(Span::width).sum();
        let room = width.saturating_sub(taken + tail.chars().count());
        spans.push(Span::styled(
            fit(&child.input, room, theme.glyphs.ellipsis),
            Style::new(),
        ));
        spans.push(Span::styled(tail, tone));
        lines.push(Line::from(spans));
        branch(app, theme, child.id, depth + 1, width, lines);
    }
}
