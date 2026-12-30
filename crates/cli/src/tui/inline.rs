use super::{
    app::{App, Click, Effect, Overlay},
    attention::{readable, under},
    changes::{self, ANSWERS, UNDO},
    permissions::explained,
    review::REVIEW,
    runs,
    sure::deletable,
    tasks,
    theme::{Theme, wrap},
};
use crate::output::{holding_word, visible};
use percent_encoding::percent_decode_str;
use protocol::{
    ApprovalKind, ApprovalView, Decision, DraftState, Ending, Holding, KeptView, OperationId,
    ReportView, Request, Role, RunId, RunView, state::RunState,
};
use ratatui::{
    crossterm::event::{KeyCode, KeyEvent, KeyModifiers},
    style::{Modifier, Style},
    text::{Line, Span},
};

pub(super) type Hit = (usize, u16, u16, Click);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked {
    Approval(OperationId),
    Report(RunId),
    Busy(RunId),
    Keep(RunId),
}

const MORE: &str = "More";
const AGAIN: &str = "Try those again";
const WATCH: &str = "Tell me if this changes";
pub(super) const HOW: &str = "left/right, then enter";

pub(super) fn opens(approval: &ApprovalView) -> bool {
    approval.tool == "web_fetch" && approval.target.is_some()
}

pub(super) fn answers(approval: &ApprovalView) -> Vec<String> {
    let names: &[&str] = match approval.kind {
        ApprovalKind::Permission if approval.once_only() => &["Yes", "No"],
        ApprovalKind::Permission if opens(approval) => &["Yes", "Yes for this site", "No"],
        ApprovalKind::Permission if approval.edit.is_some() => ANSWERS.as_slice(),
        ApprovalKind::Permission => &["Yes", "Always yes", "No"],
        ApprovalKind::Outcome => &["It happened", "It did not"],
    };
    names.iter().map(|name| (*name).to_owned()).collect()
}

pub(super) const EXPOSED: &str = "This chat, or a note it uses, has seen web pages or secrets, so this needs \
                       your yes before anything is sent.";

pub(super) const BUSY: &str = "busy or rate limited";
const PATIENCE: u8 = 3;

impl App {
    pub(super) fn pending_here(&self) -> Option<&ApprovalView> {
        self.attention.approvals().iter().find(|approval| {
            self.conversation
                .iter()
                .any(|message| under(self, approval.run, message.run))
        })
    }

    fn latest_report(&self) -> Option<(RunId, &ReportView)> {
        let last = self.conversation.last()?;
        Some((last.run, last.report.as_ref()?))
    }

    fn offer(&self) -> Option<(Asked, Vec<String>)> {
        if let Some(approval) = self.pending_here() {
            if !self.answerable(approval) {
                return None;
            }
            return Some((Asked::Approval(approval.operation), answers(approval)));
        }
        if let Some((run, failed)) = self.busy_here() {
            let names: &[&str] = if failed {
                &["Try again", "Switch model"]
            } else {
                &["Keep trying", "Switch model", "Stop"]
            };
            let mut names: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
            if failed {
                names.extend(self.after_names(run));
            }
            return Some((Asked::Busy(run), names));
        }
        let Some((run, report)) = self.latest_report() else {
            let run = self.conversation.last()?.run;
            let names = self.after_names(run);
            return (!names.is_empty()).then_some((Asked::Keep(run), names));
        };
        let owner = &self.selected;
        Some((
            Asked::Report(run),
            vec![
                format!("Continue with {owner}"),
                format!("Ask {owner} to sum it up"),
                format!("Talk to {}", report.helper),
                "See what it did".to_owned(),
                "Open in activity".to_owned(),
            ],
        ))
    }

    fn kept_offer(&self, run: RunId) -> Option<(Option<Holding>, Option<&'static str>)> {
        let run = self.runs.iter().find(|r| r.id == run)?;
        if run.parent.is_some() || run.status != RunState::Completed {
            return None;
        }
        let button = match run.kept {
            None => self.read_files(run.id).then_some(WATCH),
            Some(Holding::Changed | Holding::Broken) => Some("Check again"),
            Some(Holding::Holds | Holding::Unproven) => None,
        };
        Some((run.kept, button))
    }

    fn read_files(&self, run: RunId) -> bool {
        self.conversation.iter().filter(|m| m.run == run).any(|m| {
            m.role == Role::User && m.content.contains('@')
                || m.tools.iter().any(|call| {
                    ["read_file", "search_files", "list_files"]
                        .iter()
                        .any(|tool| call.starts_with(tool))
                })
        })
    }

    fn after_names(&self, run: RunId) -> Vec<String> {
        let kept = self.kept_offer(run).and_then(|(_, button)| button);
        let undo = self.undoable(run).then_some(UNDO);
        let review = self.reviewable(run).then_some(REVIEW);
        let known = self.runs.iter().find(|r| r.id == run);
        let more = known.is_some_and(deletable).then_some(MORE);
        let again = known
            .is_some_and(|run| run.status == RunState::Completed && !run.missing.is_empty())
            .then_some(AGAIN);
        let names = review
            .into_iter()
            .chain(again)
            .chain(kept)
            .chain(undo)
            .chain(more);
        names.map(str::to_owned).collect()
    }

    fn reviewable(&self, run: RunId) -> bool {
        self.attention.reviews().iter().any(|held| held.id == run)
    }

    pub(super) fn after_task(&mut self, run: RunId, at: usize) -> Vec<Effect> {
        match self.after_names(run).get(at) {
            Some(name) if name == UNDO => self.ask_undo(run),
            Some(name) if name == REVIEW => self.review(run),
            Some(name) if name == MORE => self.open(run, false),
            Some(name) if name == AGAIN => vec![Effect::Send(Request::Continue { run })],
            Some(_) => self.keep_or_redo(run),
            None => Vec::new(),
        }
    }

    fn keep_or_redo(&mut self, run: RunId) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return Vec::new();
        };
        match self.kept_offer(run) {
            Some((None, _)) => vec![Effect::Keep(workspace, run)],
            Some((Some(_), Some(_))) => vec![Effect::Again(workspace, run)],
            _ => Vec::new(),
        }
    }

    pub(super) fn check_again(&mut self, run: RunId, views: Vec<KeptView>) -> Vec<Effect> {
        let Some(view) = views.into_iter().find(|v| v.run == run) else {
            return Vec::new();
        };
        if !matches!(view.holding, Holding::Changed | Holding::Broken) {
            self.notice = Some(match view.holding {
                Holding::Holds => "quotes unchanged; nothing to redo".to_owned(),
                _ => "the answer quotes nothing Ren can compare".to_owned(),
            });
            return Vec::new();
        }
        let mut stale = tasks::broke(Some(&view));
        if stale.is_empty() {
            let changed = view.items.iter().filter(|i| i.holding == Holding::Changed);
            stale = changed.map(|i| i.text.as_str()).collect();
        }
        let asked = self
            .conversation
            .iter()
            .find(|m| m.run == run && m.role == Role::User)
            .map_or(view.input.as_str(), |m| m.content.as_str());
        let goal = tasks::again(asked, stale);
        self.redo(view.agent.clone(), goal)
    }

    fn busy_here(&self) -> Option<(RunId, bool)> {
        let last = self.conversation.last()?.run;
        let run = self.runs.iter().find(|run| run.id == last)?;
        match run.status {
            RunState::Failed => {
                let busy = run.error.as_ref().is_some_and(|e| e.contains(BUSY));
                busy.then_some((last, true))
            }
            RunState::Running | RunState::Waiting => {
                let waited = self.live.get(&last).is_some_and(|l| l.busy >= PATIENCE);
                waited.then_some((last, false))
            }
            RunState::Queued | RunState::Completed | RunState::Cancelled => None,
        }
    }

    fn after_busy(&mut self, run: RunId, at: usize) -> Vec<Effect> {
        let Some((_, failed)) = self.busy_here() else {
            return Vec::new();
        };
        let said = self
            .conversation
            .iter()
            .find(|m| m.run == run && m.role == Role::User)
            .map(|m| m.content.clone())
            .unwrap_or_default();
        let stop = Effect::Send(Request::Cancel { run });
        match (failed, at) {
            (true, 0) => self.send(self.selected.clone(), None, &said),
            (true, more @ 2..) => self.after_task(run, more - 2),
            (false, 0) => {
                if let Some(live) = self.live.get_mut(&run) {
                    live.busy = 0;
                }
                Vec::new()
            }
            (_, 1) => {
                self.composer.set(said);
                self.typed();
                self.onboard();
                let mut effects = vec![Effect::Discover { refresh: false }];
                if !failed {
                    effects.push(stop);
                }
                effects
            }
            _ => vec![stop],
        }
    }

    pub(super) fn focused(&self, asked: Asked) -> Option<usize> {
        if !self.composer.is_empty() {
            return None;
        }
        let waiting = match asked {
            Asked::Keep(run) => matches!(self.kept_offer(run), Some((Some(_), Some(_)))),
            _ => false,
        };
        self.focus
            .filter(|(held, _)| *held == asked)
            .map(|(_, at)| at)
            .or(waiting.then_some(0))
    }

    pub(super) fn inline_key(&mut self, key: KeyEvent) -> Option<Vec<Effect>> {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT)
            || !self.composer.is_empty()
            || self.composer.helper.is_some()
        {
            return None;
        }
        let (asked, names) = self.offer()?;
        let held = self.focused(asked);
        let reading = &self.reading;
        let away = reading.anchor.get().is_some() || reading.pending.get() != 0;
        if away
            && matches!(asked, Asked::Approval(_))
            && matches!(key.code, KeyCode::Left | KeyCode::Right | KeyCode::Enter)
        {
            reading.follow();
            if key.code == KeyCode::Enter && held.is_some() {
                return Some(Vec::new());
            }
        }
        match key.code {
            KeyCode::Right => {
                let next = held.map_or(0, |at| (at + 1).min(names.len() - 1));
                self.focus = Some((asked, next));
            }
            KeyCode::Left => {
                let first = match asked {
                    Asked::Approval(_) => names.len() - 1,
                    _ => 0,
                };
                self.focus = Some((asked, held.map_or(first, |at| at.saturating_sub(1))));
            }
            KeyCode::Esc if self.focus.is_some() => self.focus = None,
            KeyCode::Enter => {
                let Some(at) = held else {
                    let question = matches!(asked, Asked::Approval(_));
                    if question && self.composer.is_empty() {
                        self.notice = Some(changes::PICK.to_owned());
                        return Some(Vec::new());
                    }
                    return None;
                };
                self.focus = None;
                return Some(match asked {
                    Asked::Approval(operation) => self.decide(operation, at),
                    Asked::Report(_) => self.follow_report(at),
                    Asked::Busy(run) => self.after_busy(run, at),
                    Asked::Keep(run) => self.after_task(run, at),
                });
            }
            _ => return None,
        }
        Some(Vec::new())
    }

    pub(super) fn inline_click(&mut self, asked: Asked, at: usize) -> Vec<Effect> {
        if let Some(Overlay::Question(operation, _)) = self.overlay
            && asked == Asked::Approval(operation)
        {
            self.overlay = None;
            return self.decide(operation, at);
        }
        if !self.composer.is_empty() || self.composer.helper.is_some() {
            return Vec::new();
        }
        match self.offer() {
            Some((current, names)) if current == asked && at < names.len() => {
                self.focus = None;
                match asked {
                    Asked::Approval(operation) => self.decide(operation, at),
                    Asked::Report(_) => self.follow_report(at),
                    Asked::Busy(run) => self.after_busy(run, at),
                    Asked::Keep(run) => self.after_task(run, at),
                }
            }
            _ => Vec::new(),
        }
    }

    pub(super) fn chosen(&self, operation: OperationId) -> Option<usize> {
        let asked = Asked::Approval(operation);
        let held = self.focus.filter(|(held, _)| *held == asked);
        held.map(|(_, at)| at)
    }

    pub(super) fn page_answer(
        &mut self,
        operation: OperationId,
        code: KeyCode,
    ) -> Option<Vec<Effect>> {
        let approval = self.attention.approval(operation)?;
        if !self.answerable(approval) {
            return None;
        }
        let last = answers(approval).len() - 1;
        let held = self.chosen(operation);
        let next = match code {
            KeyCode::Right => held.map_or(0, |at| (at + 1).min(last)),
            KeyCode::Left => held.map_or(last, |at| at.saturating_sub(1)),
            KeyCode::Enter => {
                let Some(at) = held else {
                    self.notice = Some(changes::PICK.to_owned());
                    return Some(Vec::new());
                };
                self.focus = None;
                return Some(self.decide(operation, at));
            }
            _ => return None,
        };
        self.focus = Some((Asked::Approval(operation), next));
        Some(Vec::new())
    }

    fn decide(&mut self, operation: OperationId, at: usize) -> Vec<Effect> {
        let approvals = self.attention.approvals().iter();
        let Some(approval) = approvals
            .filter(|a| self.answerable(a))
            .find(|a| a.operation == operation)
        else {
            return Vec::new();
        };
        let decision = match (approval.kind, at) {
            (ApprovalKind::Permission, 0) => Decision::AllowOnce,
            (ApprovalKind::Permission, _) if approval.once_only() => Decision::Deny,
            (ApprovalKind::Permission, 1) if approval.edit.is_some() || opens(approval) => {
                Decision::AllowTask
            }
            (ApprovalKind::Permission, 1) => Decision::AllowAlways,
            (ApprovalKind::Permission, _) => Decision::Deny,
            (ApprovalKind::Outcome, 0) => Decision::Happened,
            (ApprovalKind::Outcome, _) => Decision::DidNotHappen,
        };
        if let Some(activity) = &mut self.attention.activity {
            activity.approvals.retain(|a| a.operation != operation);
        }
        vec![Effect::Send(Request::Decide {
            operation,
            decision,
        })]
    }

    fn follow_report(&mut self, at: usize) -> Vec<Effect> {
        let Some((_, report)) = self.latest_report() else {
            return Vec::new();
        };
        let (helper, run) = (report.helper.clone(), report.run);
        match at {
            0 => Vec::new(),
            1 => {
                self.composer.set(format!(
                    "Summarize the report from @{helper} above and say what follows from it."
                ));
                self.notice = Some("nothing was sent · press enter to send it".to_owned());
                Vec::new()
            }
            2 => self.select(helper),
            3 => self.open(run, false),
            _ => {
                self.show(super::app::View::Runs);
                self.run_index = runs::listed(self, "")
                    .iter()
                    .position(|item| item.run(self) == Some(run))
                    .unwrap_or(0);
                self.open(run, false)
            }
        }
    }
}

pub(super) fn buttons(
    theme: &Theme,
    names: &[String],
    chosen: Option<usize>,
    width: usize,
    click: impl Fn(usize) -> Click,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let mut lines = Vec::new();
    let mut hits = Vec::new();
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut used = 0;
    for (n, name) in names.iter().enumerate() {
        let (label, style) = if chosen == Some(n) {
            let style = theme
                .accent
                .add_modifier(Modifier::REVERSED | Modifier::BOLD);
            (format!("{} {name} ", theme.glyphs.pointer), style)
        } else {
            (format!("  {name} "), theme.surface)
        };
        let size = Span::raw(label.as_str()).width() + 1;
        if used + size > width && !spans.is_empty() {
            lines.push(Line::from(std::mem::take(&mut spans)));
            used = 0;
        }
        hits.push((
            lines.len(),
            u16::try_from(used).unwrap_or(u16::MAX),
            u16::try_from(size - 1).unwrap_or(u16::MAX),
            click(n),
        ));
        used += size;
        spans.extend([Span::styled(label, style), Span::raw(" ")]);
    }
    lines.push(Line::from(spans));
    (lines, hits)
}

fn barred(theme: &Theme, style: Style, lines: Vec<Line<'static>>) -> Vec<Line<'static>> {
    let bar = if theme.unicode { "┃" } else { "|" };
    lines
        .into_iter()
        .map(|line| {
            let mut spans = vec![Span::styled(format!("  {bar} "), style)];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

pub(super) fn permission(
    app: &App,
    theme: &Theme,
    approval: &ApprovalView,
    width: usize,
    here: bool,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let inner = width.saturating_sub(4).clamp(1, 86);
    let wrapped = |text: &str, style: Style| {
        wrap(text, inner)
            .into_iter()
            .map(|l| Line::styled(l, style))
            .collect::<Vec<_>>()
    };
    let agent = &approval.agent;
    let title = match approval.kind {
        ApprovalKind::Permission if opens(approval) => format!(
            "{} @{agent} wants to open an address you did not give",
            theme.glyphs.alert
        ),
        ApprovalKind::Permission => match &approval.target {
            Some(target) => format!(
                "{} @{agent} wants to {} outside this project: {target}",
                theme.glyphs.alert,
                match approval.tool.as_str() {
                    "list_files" => "list a folder",
                    "search_files" => "search",
                    _ => "read a file",
                }
            ),
            None => format!(
                "{} @{agent} wants to: {}",
                theme.glyphs.alert,
                explained(&approval.tool).0.to_lowercase()
            ),
        },
        ApprovalKind::Outcome => format!(
            "{} This action may already have happened: @{agent} {}",
            theme.glyphs.alert, approval.tool
        ),
    };
    let edit = approval
        .edit
        .as_ref()
        .filter(|_| approval.kind == ApprovalKind::Permission);
    let mut lines = match edit {
        Some(edit) => changes::asked(app, theme, approval, edit, inner, false),
        None => wrapped(&title, theme.attention),
    };
    if edit.is_none() {
        for argument in readable(&approval.arguments) {
            lines.extend(wrapped(&argument, Style::new()));
        }
    }
    if opens(approval)
        && let Some(address) = &approval.target
        && address.contains('%')
    {
        let plain = percent_decode_str(address).decode_utf8_lossy();
        let text = format!("which reads: {}", visible(&plain));
        lines.extend(wrapped(&text, Style::new()));
    }
    if approval.exposed {
        lines.extend(wrapped(EXPOSED, theme.attention));
    }
    if !here {
        let keys = match approval.kind {
            _ if edit.is_some() => {
                let keys = "ctrl+a to see the change and answer";
                lines.extend(wrapped(keys, theme.accent));
                return (barred(theme, theme.attention, lines), Vec::new());
            }
            ApprovalKind::Permission | ApprovalKind::Outcome => "ctrl+a to answer",
        };
        lines.extend(wrapped(keys, theme.accent));
        return (barred(theme, theme.attention, lines), Vec::new());
    }
    if let Some(edit) = edit {
        match app.diff_of(approval.operation) {
            Some(view) => {
                lines.extend(changes::diff(theme, view, inner));
                match edit.added + edit.removed > changes::TALL {
                    true => lines.extend(changes::asked(app, theme, approval, edit, inner, true)),
                    false => lines.push(Line::default()),
                }
            }
            None => {
                lines.extend(wrapped("getting the change to show you", theme.muted));
                return (barred(theme, theme.attention, lines), Vec::new());
            }
        }
    }
    let asked = Asked::Approval(approval.operation);
    let chosen = app.focused(asked);
    let names = answers(approval);
    let first = lines.len();
    let (rows, hits) = buttons(theme, &names, chosen, inner, |n| {
        Click::Decide(approval.operation, n)
    });
    lines.extend(rows);
    let hits = hits
        .into_iter()
        .map(|(line, x, width, click)| (first + line, x + 4, width, click))
        .collect();
    let about = about(approval, chosen, app.composer.is_empty());
    lines.extend(wrapped(&about, theme.muted));
    (barred(theme, theme.attention, lines), hits)
}

pub(super) fn about(approval: &ApprovalView, chosen: Option<usize>, free: bool) -> String {
    let agent = &approval.agent;
    let edit = approval
        .edit
        .as_ref()
        .filter(|_| approval.kind == ApprovalKind::Permission);
    let always = if approval.tool == "delegate" {
        format!("@{agent} may ask any agent without asking you again. Change it in permissions.")
    } else if let Some(folder) = &approval.folder {
        format!("@{agent} may read everything in {folder}, until you change it in permissions.")
    } else {
        format!("@{agent} may do this here without asking you, until you change it in permissions.")
    };
    match (approval.kind, chosen) {
        (_, chosen) if let Some(edit) = edit.filter(|_| free) => {
            changes::about(chosen, approval, edit)
        }
        (ApprovalKind::Permission, Some(0)) if approval.once_only() => {
            "Yes: this one time.".to_owned()
        }
        (ApprovalKind::Permission, Some(_)) if approval.once_only() => {
            "No: it carries on without this.".to_owned()
        }
        (ApprovalKind::Permission, None) if approval.once_only() && free => {
            format!("{HOW}. Nothing is sent until you choose.")
        }
        (ApprovalKind::Permission, Some(0)) if opens(approval) => {
            "Yes: this address only.".to_owned()
        }
        (ApprovalKind::Permission, Some(1)) if opens(approval) => {
            "Yes for this site: any page of it, for this task.".to_owned()
        }
        (ApprovalKind::Permission, None) if opens(approval) && free => {
            format!("{HOW}. Nothing is sent until you choose.")
        }
        (ApprovalKind::Permission, Some(0)) if approval.target.is_some() => {
            match approval.tool.as_str() {
                "read_file" => "Yes: this file only, for this task.",
                "list_files" => "Yes: the names in this folder, for this task.",
                _ => "Yes: searching here, for this task.",
            }
            .to_owned()
        }
        (ApprovalKind::Permission, Some(0)) => "Yes: this one time.".to_owned(),
        (ApprovalKind::Permission, Some(1)) => format!("Always yes: {always}"),
        (ApprovalKind::Permission, Some(_)) => "No: it carries on without this.".to_owned(),
        (ApprovalKind::Outcome, Some(_)) => "enter records your answer".to_owned(),
        (ApprovalKind::Permission, None) if free => format!("{HOW}. Always yes: {always}"),
        (_, None) if free => {
            format!("{HOW}. Nothing happens until you choose.")
        }
        (_, None) => "send or clear your message to answer here, or press ctrl+a".to_owned(),
    }
}

pub(super) fn report_actions(
    app: &App,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    match app.offer() {
        Some((asked @ Asked::Report(run), names)) => {
            let inner = width.saturating_sub(2).max(1);
            let (mut lines, hits) = buttons(theme, &names, app.focused(asked), inner, |n| {
                Click::Follow(run, n)
            });
            for line in &mut lines {
                line.spans.insert(0, Span::raw("  "));
            }
            let hits = hits
                .into_iter()
                .map(|(line, x, width, click)| (line, x + 2, width, click))
                .collect();
            (lines, hits)
        }
        _ => (Vec::new(), Vec::new()),
    }
}

pub(super) fn busy_actions(
    app: &App,
    theme: &Theme,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let Some((asked @ Asked::Busy(run), names)) = app.offer() else {
        return (Vec::new(), Vec::new());
    };
    let failed = app.busy_here().is_some_and(|(_, failed)| failed);
    let inner = width.saturating_sub(2).max(1);
    let chosen = app.focused(asked);
    let said = if failed {
        "The model is busy. Your message is saved."
    } else {
        "The model is busy. Your task is saved."
    };
    let mut lines: Vec<Line<'static>> = wrap(said, inner)
        .into_iter()
        .map(|line| Line::styled(line, theme.attention))
        .collect();
    let first = lines.len();
    let (rows, hits) = buttons(theme, &names, chosen, inner, |n| Click::Busy(run, n));
    lines.extend(rows);
    let hits = hits
        .into_iter()
        .map(|(line, x, width, click)| (first + line, x + 4, width, click))
        .collect();
    let about = match (failed, chosen) {
        (true, Some(0)) => "Try again: sends the same message once more.",
        (false, Some(0)) => "Keep trying: ren waits and carries on where it left off.",
        (_, Some(1)) => "Switch model: puts your message back to send with another model.",
        (false, Some(_)) => "Stop: ends this task.",
        (true, Some(_)) => "",
        (_, None) => "left/right, then enter.",
    };
    lines.extend(
        wrap(about, inner)
            .into_iter()
            .map(|line| Line::styled(line, theme.muted)),
    );
    (barred(theme, theme.attention, lines), hits)
}

pub(super) fn kept_rows(
    app: &App,
    theme: &Theme,
    run: RunId,
    width: usize,
) -> (Vec<Line<'static>>, Vec<Hit>) {
    let (kept, button) = app.kept_offer(run).unwrap_or_default();
    let known = app.runs.iter().find(|r| r.id == run && r.parent.is_none());
    let mut lines = Vec::new();
    if let Some((text, style)) = known.and_then(|run| ended(app, theme, run)) {
        lines.push(Line::default());
        lines.extend(
            wrap(&text, width.saturating_sub(2))
                .into_iter()
                .map(|line| Line::styled(format!("  {line}"), style)),
        );
    }
    if let Some(holding) = kept {
        let eye = if theme.unicode { "◉" } else { "o" };
        let said = match holding {
            Holding::Unproven => {
                format!("  {eye} Watching the files it read")
            }
            _ => format!(
                "  {eye} Watching {} {}",
                theme.glyphs.sep,
                holding_word(holding)
            ),
        };
        let style = match button {
            Some(_) => theme.attention,
            None => theme.muted,
        };
        lines.push(Line::styled(said, style));
    }
    let last = app.conversation.last().is_some_and(|m| m.run == run);
    let stale = kept.is_some() && button.is_some();
    if !last && !stale && !app.undoable(run) && !app.reviewable(run) {
        return (lines, Vec::new());
    }
    let names = app.after_names(run);
    if names.is_empty() || app.busy_here() == Some((run, true)) {
        return (lines, Vec::new());
    }
    let asked = Asked::Keep(run);
    let chosen = match app.offer() {
        Some((current, _)) if current == asked => app.focused(asked),
        _ => None,
    };
    let inner = width.saturating_sub(2).max(1);
    let (mut rows, hits) = buttons(theme, &names, chosen, inner, |n| Click::Keep(run, n));
    for row in &mut rows {
        row.spans.insert(0, Span::raw("  "));
    }
    let first = lines.len();
    lines.extend(rows);
    if chosen.is_none() && last && app.composer.is_empty() {
        lines.push(Line::styled(format!("  {HOW}"), theme.muted));
    }
    let hits = hits
        .into_iter()
        .map(|(line, x, width, click)| (first + line, x + 2, width, click))
        .collect();
    (lines, hits)
}

const DENIED: &str = "user denied";

fn refused_edit(app: &App, run: RunId, why: &str) -> bool {
    let messages = app.conversation.iter().filter(|m| m.run == run);
    messages.into_iter().any(|m| {
        let refused = m.failed.iter().filter(|call| call.why.contains(why));
        let failed = refused.filter_map(|call| m.tools.get(call.at));
        failed.into_iter().any(|tool| {
            let name = tool.split(' ').next().unwrap_or_default();
            matches!(name, "edit_file" | "create_file" | "remove_file")
        })
    })
}

fn left_to_do(run: &protocol::RunView) -> String {
    if run.missing.is_empty() {
        return "some parts are not done".to_owned();
    }
    let parts: String = visible(&run.missing.join("; ")).chars().take(200).collect();
    format!("not done: {parts}")
}

fn edited_tests(run: &RunView) -> String {
    let Some(paths) = run.check.as_ref().map(|check| &check.tests_changed) else {
        return String::new();
    };
    if paths.is_empty() {
        return String::new();
    }
    let names: Vec<String> = paths.iter().take(3).map(|path| visible(path)).collect();
    let more = match paths.len() - names.len() {
        0 => String::new(),
        n => format!(" and {n} more"),
    };
    format!(
        ". Read these, they change how it is tested: {}{more}",
        names.join(", ")
    )
}

pub(super) fn ended(app: &App, theme: &Theme, run: &RunView) -> Option<(String, Style)> {
    let (said, style) = outcome(app, theme, run)?;
    let said = format!("{said} {} {}", theme.glyphs.sep, visible(&run.ran_line()));
    Some((said, style))
}

fn outcome(app: &App, theme: &Theme, run: &RunView) -> Option<(String, Style)> {
    let g = theme.glyphs;
    let changed = match run.files.as_slice() {
        [] if run.draft == Some(DraftState::Discarded) => "; changes discarded".to_owned(),
        [] => String::new(),
        files => {
            let did = match run.draft {
                Some(DraftState::Open) => "Not applied yet:",
                Some(DraftState::Applied) => "Applied",
                _ => "Changed",
            };
            let names: Vec<String> = files.iter().map(|path| visible(path)).collect();
            let more = match run.changed as usize {
                n if n > names.len() => format!(" and {} more", n - names.len()),
                _ => String::new(),
            };
            let out: Vec<String> = run.left_out.iter().map(|path| visible(path)).collect();
            let out = match out.is_empty() {
                true => String::new(),
                false => format!(". Not applied: {}", out.join(", ")),
            };
            format!(". {did} {}{more}{out}", names.join(", "))
        }
    };
    let back = match run.undone {
        1 => "1 file is back as it was".to_owned(),
        n => format!("{n} files are back as they were"),
    };
    let undone = if run.undone > 0 {
        format!(". {back}")
    } else {
        String::new()
    };
    Some(match run.status {
        RunState::Completed if tasks::undone(run) => {
            let mark = super::sidebar::undo_mark(theme);
            (format!("{mark} Undone. {back}"), theme.attention)
        }
        RunState::Completed if run.draft == Some(DraftState::Discarded) => (
            format!("{} Discarded; your files are as they were", g.offline),
            theme.attention,
        ),
        RunState::Completed if run.cut => {
            let test = run
                .check
                .as_ref()
                .map_or(String::new(), |check| format!(". {}", visible(&check.said)));
            let said = format!(
                "{} Cut short by the budget, so this may be partial. Say continue to go \
                 on{test}{changed}{undone}",
                g.offline
            );
            (said, theme.attention)
        }
        RunState::Completed => {
            let took = match app.finished {
                Some((done, took, _)) if done == run.id => {
                    format!(" in {}", super::view::duration(took.as_secs()))
                }
                _ => String::new(),
            };
            let said = run.check.as_ref().map(|check| visible(&check.said));
            let test = said
                .as_ref()
                .map_or(String::new(), |said| format!(". {said}"));
            let why = said
                .clone()
                .unwrap_or_else(|| "no test was run on it".to_owned());
            let edited = edited_tests(run);
            match run.ending() {
                Some(Ending::Passed) => (
                    format!("{} Checked{took}: {why}{edited}{changed}{undone}", g.done),
                    theme.accent,
                ),
                Some(Ending::NotWorking) => (
                    format!(
                        "{} Didn't work{took}: {why}{edited}{changed}{undone}",
                        g.alert
                    ),
                    theme.attention,
                ),
                Some(Ending::Stuck) => (
                    format!(
                        "{} Stuck: {}{test}{edited}{changed}{undone}",
                        g.alert,
                        left_to_do(run)
                    ),
                    theme.attention,
                ),
                _ if run.unshown => (
                    format!(
                        "{} Not checked{took}: not all of what you asked was shown done{edited}\
                         {changed}{undone}",
                        g.offline
                    ),
                    theme.attention,
                ),
                Some(Ending::NotChecked) => (
                    format!(
                        "{} Not checked{took}: {why}{edited}{changed}{undone}",
                        g.offline
                    ),
                    theme.attention,
                ),
                _ if run.changed + run.undone == 0 && refused_edit(app, run.id, DENIED) => (
                    format!("{} Nothing changed: you said no", g.offline),
                    theme.attention,
                ),
                _ if run.changed + run.undone == 0 && refused_edit(app, run.id, "") => (
                    format!("{} Nothing changed: the change was not made", g.alert),
                    theme.attention,
                ),
                _ => (
                    format!("{} Answered{took}. No files changed{undone}", g.done),
                    theme.accent,
                ),
            }
        }
        RunState::Cancelled => (
            format!("{} Stopped{changed}{undone}", g.alert),
            theme.attention,
        ),
        RunState::Failed if run.changed + run.undone > 0 => {
            let test = run.check.as_ref().map_or(String::new(), |check| {
                format!(". Last test run: {}", visible(&check.said))
            });
            (
                format!(
                    "{} Stuck: it did not finish{test}{changed}{undone}",
                    g.failed
                ),
                theme.attention,
            )
        }
        RunState::Failed | RunState::Queued | RunState::Running | RunState::Waiting => return None,
    })
}

pub(super) fn report_header(app: &App, theme: &Theme, report: &ReportView) -> Vec<Line<'static>> {
    let mut spans = Vec::new();
    if let Some(face) = app.face(theme, &report.helper) {
        spans.extend([face, Span::raw(" ")]);
    }
    spans.push(Span::styled(report.helper.to_string(), theme.accent));
    spans.push(Span::styled(" reported back", theme.muted));
    let mut lines = vec![Line::from(spans)];
    if report.outdated {
        lines.push(Line::styled(
            format!(
                "  {} outdated: something it read has changed since",
                theme.glyphs.alert
            ),
            theme.attention,
        ));
    }
    lines
}
