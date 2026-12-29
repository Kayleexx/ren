use super::{
    app::{App, Effect, Overlay, unfinished},
    overlay::Rows,
    review,
    theme::{Theme, wrap},
};
use crate::{client::new_request_id, output};
use protocol::{
    AgentName, AgentView, ApprovalView, DiffView, EditView, OperationId, Permission, RunId,
    RunReport, UndoView,
};
use ratatui::{
    crossterm::event::KeyCode,
    style::{Modifier, Style},
    text::{Line, Span},
};

pub(super) const UNDO: &str = "Undo its changes";
pub(super) const ANSWERS: [&str; 3] = ["Yes", "Yes to all for this task", "No"];
pub(super) const TALL: u32 = 12;
pub(super) const PICK: &str = "pick with ← → first, then enter";

#[derive(Debug)]
pub(super) struct Undoing {
    run: RunId,
    made: Vec<String>,
    changed: Vec<String>,
    chosen: Option<bool>,
    seen: Option<UndoView>,
    pub(super) skip: usize,
}

impl Undoing {
    fn hopeless(&self) -> bool {
        let seen = self.seen.as_ref();
        seen.is_some_and(|seen| {
            seen.undone.is_empty() && seen.mixed.is_empty() && !seen.left.is_empty()
        })
    }
}

impl App {
    pub(super) fn diff_of(&self, operation: OperationId) -> Option<&DiffView> {
        self.diffs.get(&operation)?.as_deref()
    }

    pub(super) fn answerable(&self, approval: &ApprovalView) -> bool {
        !self.offline && (approval.edit.is_none() || self.diff_of(approval.operation).is_some())
    }

    pub(super) fn diff_effects(&mut self) -> Vec<Effect> {
        let open = match &self.overlay {
            Some(Overlay::Question(operation, _)) => self.attention.approval(*operation),
            _ => None,
        };
        let wanted: Vec<OperationId> = [self.pending_here(), open]
            .into_iter()
            .flatten()
            .filter(|approval| approval.edit.is_some())
            .map(|approval| approval.operation)
            .collect();
        let mut effects = Vec::new();
        for operation in wanted {
            self.diffs.entry(operation).or_insert_with(|| {
                effects.push(Effect::Diff(operation));
                None
            });
        }
        effects
    }

    pub(super) fn undoable(&self, run: RunId) -> bool {
        self.runs.iter().any(|r| {
            r.id == run
                && r.parent.is_none()
                && r.changed > 0
                && !unfinished(r.status)
                && r.draft != Some(protocol::DraftState::Open)
        })
    }

    pub(super) fn ask_undo(&mut self, run: RunId) -> Vec<Effect> {
        let (mut made, mut changed) = (Vec::new(), Vec::new());
        if let Some(Overlay::Task(page)) = self.overlay.take() {
            let drafted = page.report.run.draft.is_some();
            let own = page.report.edits.iter().filter(|_| !drafted);
            for edit in own.filter(|edit| !edit.undone) {
                let paths = if edit.creates {
                    &mut made
                } else {
                    &mut changed
                };
                if !paths.contains(&edit.path) {
                    paths.push(edit.path.clone());
                }
            }
            changed.retain(|path| !made.contains(path));
            self.keep_under(page);
        }
        self.overlay = Some(Overlay::Undo(Undoing {
            run,
            made,
            changed,
            chosen: None,
            seen: None,
            skip: 0,
        }));
        vec![Effect::UndoPreview(run)]
    }

    pub(super) fn undo_seen(&mut self, run: RunId, view: UndoView) {
        if let Some(Overlay::Undo(asked)) = &mut self.overlay
            && asked.run == run
        {
            asked.seen = Some(view);
        }
    }

    pub(super) fn answer_undo(&mut self, mut asked: Undoing, code: KeyCode) -> Vec<Effect> {
        if asked.hopeless() {
            if code == KeyCode::Enter {
                self.uncover();
            } else {
                self.overlay = Some(Overlay::Undo(asked));
            }
            return vec![];
        }
        if code != KeyCode::Enter || asked.chosen.is_none() {
            if code == KeyCode::Enter {
                self.notice = Some(PICK.to_owned());
            }
            asked.chosen = choose(code, asked.chosen);
            self.overlay = Some(Overlay::Undo(asked));
            return vec![];
        }
        self.uncover();
        match asked.chosen {
            Some(true) => vec![Effect::Undo(asked.run)],
            _ => vec![],
        }
    }

    pub(super) fn bypassing(&self) -> bool {
        self.bypass.is_some()
    }

    pub(super) fn bypass_on(&self, agent: &AgentName) -> Option<bool> {
        (*agent == self.selected && !self.bypassed_elsewhere()).then(|| self.bypassing())
    }

    pub(super) fn bypassed_elsewhere(&self) -> bool {
        let here = |agent: &&AgentView| agent.name == self.selected;
        !self.bypassing() && self.agents.iter().find(here).is_some_and(|a| a.bypassed)
    }

    pub(super) fn end_bypass(&mut self) -> Option<Effect> {
        if let Some((_, held)) = &self.bypass {
            let held = self.agents.iter_mut().find(|agent| agent.name == *held);
            held.into_iter().for_each(|agent| agent.bypassed = false);
        }
        self.bypass.take().map(|_| Effect::EndBypass)
    }

    pub(super) fn start_bypass(&mut self) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self.end_bypass().into_iter().collect();
        let id = new_request_id();
        self.bypass = Some((id, self.selected.clone()));
        effects.push(Effect::Bypass(id, self.selected.clone()));
        effects
    }

    pub(super) fn edit_mode(&self) -> &'static str {
        if self.bypassing() || self.bypassed_elsewhere() {
            return "bypass: writes without review";
        }
        let agent = self.agents.iter().find(|a| a.name == self.selected);
        match agent.map_or(Permission::Ask, |agent| agent.edits) {
            Permission::Allow => "writes without review",
            Permission::Ask => "",
            Permission::Deny => "may not edit",
        }
    }
}

pub(super) fn counts(theme: &Theme, edit: &EditView) -> String {
    let minus = if theme.unicode { "−" } else { "-" };
    format!("+{} {minus}{}", edit.added, edit.removed)
}

pub(super) fn asked(
    app: &App,
    theme: &Theme,
    approval: &ApprovalView,
    edit: &EditView,
    width: usize,
    again: bool,
) -> Vec<Line<'static>> {
    let does = if edit.creates { "create" } else { "edit" };
    let path = output::visible(&edit.path);
    let size = match edit.added {
        1 if edit.creates => "1 new line".to_owned(),
        n if edit.creates => format!("{n} new lines"),
        _ => counts(theme, edit),
    };
    let title = format!("@{} wants to {does} {path}   {size}", approval.agent);
    let mut lines = styled(&title, width, theme.attention);
    if again {
        lines.insert(0, Line::default());
        return lines;
    }
    if let Some(risk) = &edit.risk {
        let auto = app
            .agents
            .iter()
            .any(|a| a.name == approval.agent && a.edits == Permission::Allow);
        let lead = if auto {
            "Auto stopped to ask"
        } else {
            "Look closely"
        };
        lines.extend(styled(&format!("{lead}: {risk}"), width, theme.error));
    }
    lines
}

pub(super) fn styled(text: &str, width: usize, style: Style) -> Vec<Line<'static>> {
    wrap(text, width)
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect()
}

pub(super) fn diff(theme: &Theme, view: &DiffView, width: usize) -> Vec<Line<'static>> {
    let rows = output::diff_rows(view);
    let widest = rows.iter().filter_map(|(at, ..)| *at).max().unwrap_or(0);
    let digits = widest.to_string().len().max(4);
    let room = width.saturating_sub(digits + 3);
    let mut lines = Vec::new();
    for (at, mark, text) in rows {
        let (mark, style) = match mark {
            '+' => ("+", theme.accent),
            '-' if theme.unicode => ("−", theme.error),
            '-' => ("-", theme.error),
            _ => (" ", Style::new()),
        };
        let number = at.map_or_else(String::new, |at| at.to_string());
        for (part, text) in wrap(&text, room).into_iter().enumerate() {
            let lead = if part == 0 { number.as_str() } else { "" };
            lines.push(Line::from(vec![
                Span::styled(format!("{lead:>digits$} "), theme.muted),
                Span::styled(format!("{mark} {text}"), style),
            ]));
        }
    }
    lines
}

pub(super) fn shown(theme: &Theme, report: &RunReport, width: usize) -> Vec<Line<'static>> {
    let mut lines = Vec::new();
    for view in &report.diffs {
        lines.push(Line::default());
        let title = output::visible(&view.edit.path);
        lines.extend(styled(&title, width, theme.muted));
        lines.extend(diff(theme, view, width));
    }
    if report.diffs.len() < report.edits.len() {
        let text = "Some changes are too long to show here.";
        lines.extend(styled(text, width, theme.muted));
    }
    if let Some(text) = &report.test_output {
        lines.push(Line::default());
        lines.push(Line::styled("LAST TEST RUN", theme.muted));
        for line in text.lines() {
            lines.extend(styled(&output::visible(line), width, Style::new()));
        }
    }
    lines
}

pub(super) fn about(chosen: Option<usize>, approval: &ApprovalView, edit: &EditView) -> String {
    let agent = &approval.agent;
    match chosen {
        Some(0) => "Yes: only this change.".to_owned(),
        Some(1) => format!(
            "Yes to all: @{agent} may change more files here until this task ends. Risky changes \
             still ask."
        ),
        Some(_) => {
            "No: the file stays as it is, and this task changes no more files until you ask."
                .to_owned()
        }
        None if edit.added + edit.removed > TALL => {
            "left/right, then enter. Scroll up to read the whole change.".to_owned()
        }
        None => "left/right, then enter. Nothing changes until you choose.".to_owned(),
    }
}

pub(super) fn warning(rows: &Rows<'_>, app: &App, chosen: Option<bool>) -> Vec<Line<'static>> {
    let theme = rows.theme;
    let agent = &app.selected;
    let mut lines = rows.prose(&format!("Turn on BYPASS for @{agent}?"), theme.error);
    lines.push(Line::default());
    let text = format!(
        "@{agent} writes its changes straight into this project when a task ends, without a \
         review. That includes risky files: build files, settings and scripts.\n\n\
         A web page or a file could trick the agent into a bad change, and nothing would stop it.\n\n\
         Still blocked: files Ren recognises as holding passwords or keys, .git, and everything outside this project. \
         You can undo the changes when the task ends.\n\n\
         It ends when you close this window, switch agent or start a new conversation. Ren never \
         turns it on by itself."
    );
    lines.extend(rows.prose(&text, Style::new()));
    lines.push(Line::default());
    lines.extend(either(rows, "Keep asking me", "Turn on BYPASS", chosen));
    lines
}

pub(super) fn undoing(
    rows: &Rows<'_>,
    asked: &Undoing,
) -> (Vec<Line<'static>>, Vec<Line<'static>>) {
    let theme = rows.theme;
    let mut lines = rows.prose("Undo what this task did to your files?", theme.attention);
    lines.push(Line::default());
    let left = asked.seen.as_ref().map_or(&[][..], |seen| &seen.left);
    let kept = |path: &&String| !left.iter().any(|left| left.path == **path);
    let changed = match &asked.seen {
        Some(seen) if asked.made.is_empty() && asked.changed.is_empty() => &seen.undone,
        _ => &asked.changed,
    };
    let named = [
        ("WILL BE DELETED", &asked.made, theme.error),
        ("GO BACK AS THEY WERE", changed, theme.accent),
    ];
    for (title, paths, style) in named {
        let mut paths = paths.iter().filter(kept).peekable();
        if paths.peek().is_none() {
            continue;
        }
        lines.push(Line::styled(title, theme.muted));
        for path in paths {
            lines.extend(rows.prose(&output::visible(path), style));
        }
        lines.push(Line::default());
    }
    let mixed = asked.seen.as_ref().map_or(&[][..], |seen| &seen.mixed);
    if !mixed.is_empty() {
        lines.push(Line::styled(
            "ONLY ITS OWN LINES GO, YOURS STAY",
            theme.muted,
        ));
        for file in mixed {
            lines.extend(rows.prose(&output::visible(&file.path), theme.accent));
            lines.extend(review::marked(theme, &file.diff, rows.width));
        }
        lines.push(Line::default());
    }
    if !left.is_empty() {
        lines.push(Line::styled("WILL BE LEFT ALONE", theme.muted));
        for left in left {
            let text = format!("{}: {}", output::visible(&left.path), left.why);
            lines.extend(rows.prose(&text, theme.attention));
        }
        lines.push(Line::default());
    }
    let mut foot = Vec::new();
    if asked.hopeless() {
        foot.extend(rows.prose("Nothing to undo.", Style::new()));
        foot.push(rows.muted("enter or esc to go back"));
        return (lines, foot);
    }
    if asked.seen.is_none() {
        lines.extend(rows.prose("Checking your files...", theme.muted));
    } else if asked.made.is_empty() && asked.changed.is_empty() && mixed.is_empty() {
        lines.extend(rows.prose(
            "Files it made are deleted. Files it changed go back as they were.",
            Style::new(),
        ));
    }
    foot.extend(rows.prose("There is no redo.", Style::new()));
    foot.push(Line::default());
    foot.extend(either(rows, "Keep the changes", "Undo them", asked.chosen));
    (lines, foot)
}

pub(super) fn either(
    rows: &Rows<'_>,
    no: &str,
    yes: &str,
    chosen: Option<bool>,
) -> [Line<'static>; 2] {
    let theme = rows.theme;
    let button = |name: &str, on: bool, style: Style| {
        if on {
            let mark = theme.glyphs.pointer;
            let style = style.add_modifier(Modifier::REVERSED | Modifier::BOLD);
            Span::styled(format!("{mark} {name} "), style)
        } else {
            Span::styled(format!("  {name} "), theme.surface)
        }
    };
    [
        Line::from(vec![
            button(no, chosen == Some(false), theme.accent),
            Span::raw("  "),
            button(yes, chosen == Some(true), theme.error),
        ]),
        rows.muted("left/right, then enter    esc back"),
    ]
}

pub(super) fn choose(code: KeyCode, chosen: Option<bool>) -> Option<bool> {
    match code {
        KeyCode::Left => Some(false),
        KeyCode::Right => Some(chosen.is_some()),
        _ => chosen,
    }
}

pub(super) fn undone(rows: &Rows<'_>, view: &UndoView) -> Vec<Line<'static>> {
    let theme = rows.theme;
    let mut lines = Vec::new();
    if !view.undone.is_empty() {
        lines.push(Line::styled("UNDONE", theme.muted));
        for path in &view.undone {
            let text = format!("{} {}", theme.glyphs.done, output::visible(path));
            lines.extend(rows.prose(&text, theme.accent));
        }
        lines.push(Line::default());
    }
    if !view.left.is_empty() {
        lines.push(Line::styled("LEFT ALONE", theme.muted));
        for left in &view.left {
            let text = format!(
                "{} {}: {}",
                theme.glyphs.alert,
                output::visible(&left.path),
                left.why
            );
            lines.extend(rows.prose(&text, theme.attention));
        }
        lines.push(Line::default());
    }
    lines.push(rows.muted("esc back"));
    lines
}

pub(super) fn made(
    theme: &Theme,
    edits: &[EditView],
    waiting: bool,
    width: usize,
) -> Vec<Line<'static>> {
    if edits.is_empty() {
        return Vec::new();
    }
    let sep = theme.glyphs.sep;
    let mut lines = vec![
        Line::default(),
        Line::styled(
            if waiting {
                "CHANGES WAITING FOR YOU"
            } else {
                "FILES IT CHANGED"
            },
            theme.muted,
        ),
    ];
    for (place, edit) in edits.iter().enumerate() {
        let same = |other: &&EditView| other.path == edit.path && other.undone == edit.undone;
        if edits[..place].iter().any(|other| same(&other)) {
            continue;
        }
        let times = edits.iter().filter(same).count();
        let new = if edits.iter().filter(same).any(|other| other.creates) {
            " new"
        } else {
            ""
        };
        let undone = if edit.undone {
            format!(" {sep} undone")
        } else {
            String::new()
        };
        let size = match times {
            1 => counts(theme, edit),
            n => format!("{n} changes"),
        };
        let text = format!("{}{new}   {size}{undone}", output::visible(&edit.path));
        let style = if edit.undone {
            theme.muted
        } else {
            Style::new()
        };
        lines.extend(styled(&text, width, style));
    }
    lines
}

pub(super) fn label(theme: &Theme, room: usize, elsewhere: bool) -> Option<Span<'static>> {
    let style = theme
        .error
        .add_modifier(Modifier::REVERSED | Modifier::BOLD);
    let sep = theme.glyphs.sep;
    let what = match elsewhere {
        true => "set in another window",
        false => "writes without review",
    };
    [
        format!(" BYPASS ON {sep} {what} "),
        " BYPASS ON ".to_owned(),
    ]
    .into_iter()
    .map(|text| Span::styled(text, style))
    .find(|span| span.width() < room)
}
