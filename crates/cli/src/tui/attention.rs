//! What needs the user and what happened while they were away, from the daemon's records.

use super::{
    app::{App, unfinished},
    permissions::explained,
    theme::{Theme, fit, window, wrap},
};
use protocol::{
    ActivityKind, ActivityView, ApprovalKind, ApprovalView, Decision, EventCursor, ObjectiveStop,
    OperationId, RunId, StoppedView, WorkspaceId, state::RunState,
};
use ratatui::{
    crossterm::event::KeyCode,
    style::Style,
    text::{Line, Span},
};
use std::{collections::BTreeMap, io, path::Path};

const FILE: &str = "seen.json";

#[derive(Debug, Default)]
pub(super) struct Attention {
    /// Where this client stopped reading last time.
    pub since: Option<EventCursor>,
    pub activity: Option<ActivityView>,
    /// The news has been looked at.
    pub read: bool,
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
        match (self.approvals(), self.stopped()) {
            ([], []) if self.read => None,
            ([], []) => {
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
            ([only], []) => Some(format!("@{} needs your answer {sep} ctrl+a", only.agent)),
            ([], [only]) => Some(format!("@{}'s objective stopped {sep} ctrl+a", only.agent)),
            _ => Some(format!("{} things need you {sep} /inbox", self.needs())),
        }
    }

    pub(super) fn stopped(&self) -> &[StoppedView] {
        self.activity.as_ref().map_or(&[], |a| &a.stopped)
    }

    pub(super) fn waits_on(&self, agent: &protocol::AgentName) -> bool {
        self.approvals().iter().any(|a| a.agent == *agent)
            || self.stopped().iter().any(|held| held.agent == *agent)
    }

    pub(super) fn needs(&self) -> usize {
        self.approvals().len() + self.stopped().len()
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
    let approvals = app.attention.approvals().iter().map(|approval| {
        let (name, _) = explained(&approval.tool);
        let label = format!(
            "@{} needs your answer to {}",
            approval.agent,
            name.to_lowercase()
        );
        (label, Needed::Answer(approval.operation))
    });
    let stopped = app.attention.stopped().iter().map(|held| {
        let label = format!("@{} {}: {}", held.agent, briefly(held.stop), held.goal);
        (label, Needed::Decide(held.run))
    });
    approvals.chain(stopped).collect()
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
}

pub(super) fn inbox(
    app: &App,
    theme: &Theme,
    width: usize,
    room: usize,
    chosen: usize,
) -> Vec<Line<'static>> {
    let needed = needed(app);
    let mut lines = Vec::new();
    if !needed.is_empty() {
        lines.push(Line::styled(
            format!("NEEDS YOU {} {}", theme.glyphs.sep, needed.len()),
            theme.attention,
        ));
        for at in window(chosen.min(needed.len() - 1), needed.len(), room.max(1)) {
            let mark = if at == chosen {
                format!("{} ", theme.glyphs.pointer)
            } else {
                "  ".to_owned()
            };
            let text = format!("{mark}{}", needed[at].0);
            lines.push(Line::styled(
                fit(&text, width, theme.glyphs.ellipsis),
                theme.attention,
            ));
        }
    }
    let news = chosen.checked_sub(needed.len());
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
    let mut lines = vec![Line::styled("WHILE YOU WERE AWAY", theme.muted)];
    let range = window(
        chosen.filter(|at| *at < items.len()).unwrap_or(0),
        items.len(),
        limit.max(1),
    );
    lines.extend(range.map(|position| {
        let item = &items[position];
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
        let text = format!(
            "{mark}@{} {} {} {}",
            item.run.agent,
            described(item.kind),
            theme.glyphs.sep,
            item.run.input
        );
        Line::styled(fit(&text, width, theme.glyphs.ellipsis), style)
    }));
    if let Some(more) = items.len().checked_sub(limit).filter(|n| *n > 0) {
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
