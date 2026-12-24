//! What needs the user and what happened while they were away, from the daemon's records.

use super::{
    app::{App, unfinished},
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
        approvals.chain(stopped).chain(broken).collect()
    }

    fn pressing(&self) -> Vec<(protocol::AgentName, Needed)> {
        let mut pressing = self.every();
        pressing.retain(|(_, needed)| !self.postponed(*needed));
        pressing
    }

    pub(super) fn dismiss(&mut self, runs: &[RunId]) {
        if let Some(activity) = &mut self.activity {
            activity.items.retain(|item| !runs.contains(&item.run.id));
        }
    }

    pub(super) fn approvals(&self) -> &[ApprovalView] {
        self.activity.as_ref().map_or(&[], |a| &a.approvals)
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
                Some(format!("{what} while you were away {sep} /inbox"))
            }
            [(agent, Needed::Answer(_))] => {
                Some(format!("@{agent} needs your answer {sep} ctrl+a"))
            }
            [(agent, Needed::Decide(_))] => {
                Some(format!("@{agent}'s objective stopped {sep} ctrl+a"))
            }
            [(agent, Needed::Broke(_))] => Some(format!(
                "@{agent}'s kept result no longer holds {sep} ctrl+a"
            )),
            several => Some(format!("{} things need you {sep} /inbox", several.len())),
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
pub(super) fn answer(approval: &ApprovalView, code: KeyCode) -> Option<Decision> {
    match (approval.kind, code) {
        (ApprovalKind::Permission, KeyCode::Char('o')) => Some(Decision::AllowOnce),
        (ApprovalKind::Permission, KeyCode::Char('a')) => Some(Decision::AllowAlways),
        (ApprovalKind::Permission, KeyCode::Char('d')) => Some(Decision::Deny),
        (ApprovalKind::Outcome, KeyCode::Char('y')) => Some(Decision::Happened),
        (ApprovalKind::Outcome, KeyCode::Char('n')) => Some(Decision::DidNotHappen),
        _ => None,
    }
}

pub(super) fn buttons(
    theme: &Theme,
    kind: ApprovalKind,
) -> (Line<'static>, Vec<(u16, u16, KeyCode)>) {
    let labels: &[(&str, char)] = match kind {
        ApprovalKind::Permission => &[("allow once", 'o'), ("always allow", 'a'), ("deny", 'd')],
        ApprovalKind::Outcome => &[("it happened", 'y'), ("it did not", 'n')],
    };
    let mut spans = Vec::new();
    let mut spots = Vec::new();
    let mut at = 0u16;
    for (label, key) in labels {
        let text = format!("[ {label} ]");
        let width = text.chars().count() as u16;
        spots.push((at, width, KeyCode::Char(*key)));
        spans.push(Span::styled(text, theme.attention));
        spans.push(Span::raw("  "));
        at += width + 2;
    }
    (Line::from(spans), spots)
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
    let (what, keys) = match approval.kind {
        ApprovalKind::Permission => {
            let (name, about) = explained(&approval.tool);
            (
                format!(
                    "@{} wants to: {}\n{about}",
                    approval.agent,
                    name.to_lowercase()
                ),
                "press o  allow once: only this call\npress a  always allow: every later call by this \
                 agent in this workspace, until you change it in permissions\npress d  deny\n\
                 Enter does not answer. esc decides later.",
            )
        }
        ApprovalKind::Outcome => (
            format!(
                "This action may already have happened: @{} {}\nCheck before answering.",
                approval.agent, approval.tool
            ),
            "press y  it happened\npress n  it did not\nEnter does not answer. esc decides later.",
        ),
    };
    let task = app
        .runs
        .iter()
        .find(|r| r.id == approval.run)
        .map_or_else(String::new, |r| format!("\nfor: {}", r.input));
    let mut lines: Vec<Line<'static>> = wrap(keys, width)
        .into_iter()
        .map(|l| Line::styled(l, theme.attention))
        .collect();
    lines.push(Line::default());
    lines.extend(
        wrap(&format!("{what}{task}"), width)
            .into_iter()
            .map(Line::from),
    );
    lines.push(Line::default());
    // Shown whole: nobody should approve arguments they cannot read.
    lines.extend(
        readable(&approval.arguments)
            .iter()
            .flat_map(|l| wrap(l, width))
            .map(|l| Line::styled(l, theme.attention)),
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
        ActivityKind::Recovered => "recovered after an interruption",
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
        let (name, _) = explained(&approval.tool);
        let task = app
            .runs
            .iter()
            .find(|run| run.id == approval.run)
            .and_then(|run| run.input.lines().next())
            .map_or_else(String::new, |task| format!(": {task}"));
        let label = format!(
            "@{} needs your answer to {}{task}",
            approval.agent,
            name.to_lowercase()
        );
        (label, Needed::Answer(approval.operation))
    });
    let stopped = app.attention.stopped().iter().map(|held| {
        let label = format!("@{} {}: {}", held.agent, briefly(held.stop), held.goal);
        (label, Needed::Decide(held.run))
    });
    let broken = app.attention.broken().iter().map(|held| {
        let label = format!(
            "@{} no longer holds, {} of {} broke: {}",
            held.agent, held.broken, held.total, held.input
        );
        (label, Needed::Broke(held.run))
    });
    approvals.chain(stopped).chain(broken).collect()
}

pub(super) const fn briefly(stop: ObjectiveStop) -> &'static str {
    match stop {
        ObjectiveStop::Budget => "is out of budget",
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

pub(super) enum Row {
    Need(Needed),
    News(News),
}

pub(super) fn rows(app: &App) -> Vec<Row> {
    let needs = needed(app).into_iter().chain(postponed(app));
    needs
        .map(|(_, needed)| Row::Need(needed))
        .chain(news(app.attention.items()).into_iter().map(Row::News))
        .collect()
}

pub(super) fn inbox(
    app: &App,
    theme: &Theme,
    width: usize,
    room: usize,
    chosen: usize,
) -> Vec<Line<'static>> {
    let (now, later) = (needed(app), postponed(app));
    let total = now.len() + later.len();
    let mut lines = Vec::new();
    let mut shown = window(
        chosen.min(total.saturating_sub(1)),
        total,
        room.saturating_sub(2).max(1),
    );
    let mut list = |lines: &mut Vec<Line<'static>>,
                    heading: &str,
                    all: &[(String, Needed)],
                    first: usize,
                    tone: Style| {
        let visible: Vec<usize> = shown
            .clone()
            .filter(|at| (first..first + all.len()).contains(at))
            .collect();
        if visible.is_empty() {
            return;
        }
        let heading = format!("{heading} {} {}", theme.glyphs.sep, all.len());
        lines.push(Line::styled(heading, tone));
        for at in visible {
            let mark = if at == chosen {
                format!("{} ", theme.glyphs.pointer)
            } else {
                "  ".to_owned()
            };
            let text = format!("{mark}{}", all[at - first].0);
            lines.push(Line::styled(fit(&text, width, theme.glyphs.ellipsis), tone));
        }
        shown.start = shown.start.max(first);
    };
    list(&mut lines, "NEEDS YOU", &now, 0, theme.attention);
    list(&mut lines, "LATER", &later, now.len(), theme.muted);
    let news = chosen.checked_sub(total);
    let room = room.saturating_sub(lines.len() + 1);
    let after = away(app, theme, width, room, Some(news.unwrap_or(usize::MAX)));
    if !lines.is_empty() && !after.is_empty() {
        lines.push(Line::default());
    }
    lines.extend(after);
    lines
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
            (RunState::Completed, _) => "done",
            (RunState::Failed, _) => "failed",
            (RunState::Cancelled, _) => "cancelled",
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
