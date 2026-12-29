use super::{
    app::{App, unfinished},
    overlay::Rows,
    theme::{Theme, window, wrap},
};
use protocol::{ObjectiveView, RequirementState, RunView, Support, state::RunState};
use ratatui::{
    crossterm::event::KeyCode,
    style::Style,
    text::{Line, Span},
};

pub(super) fn steer(
    objective: &ObjectiveView,
    run: &RunView,
    key: char,
) -> Option<protocol::ObjectiveAction> {
    use protocol::ObjectiveAction::{Confirm, Pause, Raise, Resume};
    let live = unfinished(run.status);
    match key {
        'p' if live
            && matches!(
                objective.stop,
                Some(protocol::ObjectiveStop::Budget | protocol::ObjectiveStop::Deadline)
            ) =>
        {
            None
        }
        'p' if live && objective.stop.is_some() => Some(Resume),
        'p' if live => Some(Pause),
        'r' if live => {
            let b = objective.budget;
            Some(Raise {
                budget: protocol::Budget {
                    tokens: b.tokens.saturating_mul(2),
                    calls: b.calls.map(|c| c.saturating_mul(2)),
                    active_secs: b.active_secs.saturating_mul(2),
                    deadline: None,
                    helpers: b.helpers,
                    review: b.review,
                    grows: b.grows,
                    edits: b.edits,
                },
            })
        }
        'y' if run.status == RunState::Completed && !objective.confirmed => Some(Confirm),
        _ => None,
    }
}

type Kept = (String, String, bool);

#[derive(Debug)]
pub(super) struct Plan {
    pub run: protocol::RunId,
    goal: String,
    requirements: Vec<(String, String)>,
    index: usize,
    typing: Option<String>,
    removing: bool,
    keeping: Option<(String, Vec<Kept>)>,
    current: Vec<String>,
}

pub(super) enum Planned {
    Stay,
    Back,
    Send(protocol::ObjectiveAction),
}

impl Plan {
    pub(super) fn typing(&self) -> bool {
        self.typing.is_some()
    }

    pub(super) fn new(objective: &ObjectiveView) -> Self {
        Self {
            run: objective.run,
            goal: objective.goal.clone(),
            requirements: objective
                .requirements
                .iter()
                .filter(|r| !r.removed)
                .map(|r| (r.id.clone(), r.text.clone()))
                .collect(),
            index: 0,
            typing: None,
            removing: false,
            keeping: None,
            current: objective
                .requirements
                .iter()
                .filter(|r| !r.removed && r.revision >= objective.goal_revision)
                .map(|r| r.id.clone())
                .collect(),
        }
    }

    pub(super) fn shortcuts(&self) -> Vec<(char, &'static str)> {
        let chosen = self.keeping.is_none() && self.index < self.requirements.len();
        let does = if self.removing {
            "remove it, yes"
        } else {
            "remove this part"
        };
        let tie = (chosen && !self.removing).then_some(('t', "my test checks this part"));
        chosen
            .then_some(('x', does))
            .into_iter()
            .chain(tie)
            .collect()
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Some(typing) = &mut self.typing {
            typing.extend(text.chars().map(|c| if c.is_control() { ' ' } else { c }));
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Planned {
        use protocol::ObjectiveAction::{Add, Remove, Revise, Reword};
        if self.keeping.is_some() {
            return self.keep_key(code);
        }
        let removing = std::mem::take(&mut self.removing);
        let add = self.requirements.len();
        let chosen = self.requirements.get(self.index);
        if let Some(typing) = &mut self.typing {
            match code {
                KeyCode::Char(c) => typing.push(c),
                KeyCode::Backspace => {
                    typing.pop();
                }
                KeyCode::Esc => self.typing = None,
                KeyCode::Enter if !typing.trim().is_empty() => {
                    let text = typing.trim().to_owned();
                    if chosen.is_none() && self.index != add && !self.current.is_empty() {
                        let kept = self
                            .requirements
                            .iter()
                            .filter(|(id, _)| self.current.contains(id))
                            .map(|(id, words)| (id.clone(), words.clone(), false))
                            .collect();
                        self.keeping = Some((text, kept));
                        self.typing = None;
                        self.index = 0;
                        return Planned::Stay;
                    }
                    return Planned::Send(match chosen {
                        Some((id, _)) => Reword {
                            id: id.clone(),
                            text,
                        },
                        None if self.index == add => Add { text },
                        None => Revise {
                            goal: text,
                            keep: Vec::new(),
                        },
                    });
                }
                _ => {}
            }
            return Planned::Stay;
        }
        match code {
            KeyCode::Esc => return Planned::Back,
            KeyCode::Up => self.index = self.index.saturating_sub(1),
            KeyCode::Down => self.index = (self.index + 1).min(add + 1),
            KeyCode::Enter => {
                self.typing = Some(match chosen {
                    Some((_, text)) => text.clone(),
                    None if self.index == add => String::new(),
                    None => self.goal.clone(),
                });
            }
            KeyCode::Char('t') => {
                if let Some((id, _)) = chosen {
                    return Planned::Send(protocol::ObjectiveAction::Tie { id: id.clone() });
                }
            }
            KeyCode::Char('x') => match chosen {
                Some((id, _)) if removing => return Planned::Send(Remove { id: id.clone() }),
                Some(_) => self.removing = true,
                None => {}
            },
            _ => {}
        }
        Planned::Stay
    }

    fn keep_key(&mut self, code: KeyCode) -> Planned {
        let Some((goal, rows)) = &mut self.keeping else {
            return Planned::Stay;
        };
        match code {
            KeyCode::Esc => {
                self.keeping = None;
                self.index = 0;
            }
            KeyCode::Up => self.index = self.index.saturating_sub(1),
            KeyCode::Down => self.index = (self.index + 1).min(rows.len()),
            KeyCode::Enter => match rows.get_mut(self.index) {
                Some(row) => row.2 = !row.2,
                None => {
                    return Planned::Send(protocol::ObjectiveAction::Revise {
                        goal: goal.clone(),
                        keep: rows
                            .iter()
                            .filter(|row| row.2)
                            .map(|row| row.0.clone())
                            .collect(),
                    });
                }
            },
            _ => {}
        }
        Planned::Stay
    }

    pub(super) fn draw(
        &self,
        rows: &Rows<'_>,
        room: usize,
    ) -> (Vec<Line<'static>>, Vec<(u16, u16, KeyCode)>) {
        let add = self.requirements.len();
        let mut lines = Vec::new();
        if let Some((goal, kept)) = &self.keeping {
            lines.extend(rows.prose(&format!("new goal: {goal}"), rows.theme.strong));
            lines.extend(rows.prose(
                "Which parts are unchanged? The rest is checked again.",
                rows.theme.muted,
            ));
            for at in window(self.index, kept.len() + 1, room.saturating_sub(6).max(1)) {
                let text = match kept.get(at) {
                    Some((id, words, keep)) => {
                        format!("[{}] {id}  {words}", if *keep { "x" } else { " " })
                    }
                    None => "change the goal".to_owned(),
                };
                lines.push(rows.row(at == self.index, &text));
            }
            lines.push(Line::default());
            let (line, spots) = buttons(
                rows,
                &[
                    ("choose", KeyCode::Enter),
                    ("up", KeyCode::Up),
                    ("down", KeyCode::Down),
                    ("back", KeyCode::Esc),
                ],
            );
            lines.push(line);
            return (lines, spots);
        }
        for at in window(self.index, add + 2, room.saturating_sub(5).max(1)) {
            let text = match self.requirements.get(at) {
                Some((id, text)) => format!("{id}  {text}"),
                None if at == add => "+ add a requirement".to_owned(),
                None => format!("goal  {}", self.goal),
            };
            lines.push(rows.row(at == self.index, &text));
        }
        lines.push(Line::default());
        let mut shown: Vec<(&str, KeyCode)> = Vec::new();
        if let Some(typing) = &self.typing {
            let typed: Vec<char> = typing.chars().collect();
            let tail: String = typed[typed.len().saturating_sub(400)..].iter().collect();
            lines.extend(rows.prose(&format!("> {tail}_"), rows.theme.strong));
            shown.extend([("save", KeyCode::Enter), ("cancel", KeyCode::Esc)]);
        } else {
            let note = if self.removing {
                "remove it? press alt+x again. It will not count as done."
            } else {
                "Changing one part keeps the work on the others."
            };
            lines.push(rows.muted(note));
            shown.extend([("change", KeyCode::Enter), ("up", KeyCode::Up)]);
            shown.push(("down", KeyCode::Down));
            if self.index < add {
                shown.push(("alt+x remove", KeyCode::Char('x')));
                shown.push(("alt+t my test checks it", KeyCode::Char('t')));
            }
            shown.push(("back", KeyCode::Esc));
        }
        let (line, spots) = buttons(rows, &shown);
        lines.push(line);
        (lines, spots)
    }
}

pub(super) fn buttons(
    rows: &Rows<'_>,
    shown: &[(&str, KeyCode)],
) -> (Line<'static>, Vec<(u16, u16, KeyCode)>) {
    let mut spans = Vec::new();
    let mut spots = Vec::new();
    let mut at = 0u16;
    for (label, key) in shown {
        let text = format!("[ {label} ]");
        let width = text.chars().count() as u16;
        spots.push((at, width, *key));
        spans.push(Span::styled(text, rows.theme.accent));
        spans.push(Span::raw(" "));
        at += width + 1;
    }
    (Line::from(spans), spots)
}

pub(super) fn lines(
    objective: &ObjectiveView,
    run: &RunView,
    theme: &Theme,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = Vec::new();
    let state = match (objective.stop, run.status) {
        (_, RunState::Completed) if objective.confirmed => {
            ("done, confirmed by you".to_owned(), theme.accent)
        }
        (_, RunState::Completed) => match objective.shortfall() {
            Some(shortfall) => (shortfall, theme.attention),
            None => (
                "finished: its work shows every part".to_owned(),
                theme.accent,
            ),
        },
        (Some(stop), _) => (stop.explain().to_owned(), theme.attention),
        _ if objective.active_helpers() > 0 => (
            format!(
                "working with {}",
                super::kit::many(objective.active_helpers(), "helper")
            ),
            theme.muted,
        ),
        _ => ("working".to_owned(), theme.muted),
    };
    let revision = if objective.revision > 1 {
        format!(" (revision {})", objective.revision)
    } else {
        String::new()
    };
    let head = format!("goal{revision} ");
    let mut label = Span::styled(head.clone(), theme.strong);
    for line in wrap(&state.0, width.saturating_sub(head.len())) {
        lines.push(Line::from(vec![label, Span::styled(line, state.1)]));
        label = Span::raw(" ".repeat(head.len()));
    }
    if objective.budget.edits && unfinished(run.status) {
        let writes = "writes without review: changes go into your files when it finishes";
        for line in wrap(writes, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), theme.error));
        }
    }
    if let Some(detail) = &objective.stop_detail {
        for line in wrap(detail, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), theme.muted));
        }
    }
    if objective.requirements.is_empty() {
        lines.push(Line::styled("  no requirements yet", theme.muted));
    }
    for r in &objective.requirements {
        let (mark, tone) = match r.state {
            RequirementState::Pending if r.assignee.is_some() => (g.option, theme.accent),
            RequirementState::Done => (g.done, theme.accent),
            RequirementState::Pending => (g.option, theme.muted),
            RequirementState::Unchecked => (g.offline, theme.attention),
            RequirementState::Blocked => (g.alert, theme.attention),
            RequirementState::Dropped => ("-", theme.muted),
        };
        let mut how = match (&r.assignee, r.support) {
            _ if r.removed => "removed by you".to_owned(),
            (Some(agent), _) => format!("@{agent} is working on it"),
            (None, Some(Support::Current)) if run.status == RunState::Completed => {
                "has a source: current when it finished".to_owned()
            }
            (None, Some(support)) => support.said(),
            (None, None) if r.state == RequirementState::Unchecked => {
                "model says so: not checked".to_owned()
            }
            (None, None) => r.state.as_str().to_owned(),
        };
        if !r.waits.is_empty() {
            how = format!("waits for {}", r.waits.join(", "));
        } else if !r.after.is_empty() {
            how.push_str(&format!(", after {}", r.after.join(", ")));
        }
        if r.revision < objective.goal_revision && !r.removed {
            how.push_str(", earlier goal");
        }
        if let Some(note) = &r.note {
            how.push_str(&format!(": {note}"));
        }
        let text = format!("{mark} {} {}  ({how})", r.id, r.text);
        for (index, line) in wrap(&text, width.saturating_sub(2)).into_iter().enumerate() {
            let style = if index == 0 { tone } else { theme.muted };
            lines.push(Line::styled(format!("  {line}"), style));
        }
    }
    for change in &objective.history {
        for line in wrap(&format!("changed  {change}"), width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), theme.attention));
        }
    }
    let spent = objective.spent;
    let budget = objective.budget;
    let calls = budget
        .calls
        .map_or(super::kit::many(spent.calls, "step"), |c| {
            format!("{} of {c} steps", spent.calls)
        });
    let mut used = format!(
        "read and wrote about {} {} {calls} {} {} of {} min working",
        super::kit::tokens_of(spent.tokens, budget.tokens),
        g.sep,
        g.sep,
        spent.active_secs / 60,
        budget.active_secs / 60,
    );
    if spent.uncertain_tokens > 0 {
        used.push_str(&format!(
            " {} {} of them in steps that were cut off",
            g.sep,
            super::kit::tokens(spent.uncertain_tokens)
        ));
    }
    if spent.unreported_calls > 0 {
        used.push_str(&format!(
            " {} {} estimated",
            g.sep,
            super::kit::many(spent.unreported_calls, "step")
        ));
    }
    if objective.models.len() > 1 {
        for model in &objective.models {
            let place = if model.hosted {
                "hosted"
            } else {
                "on this machine"
            };
            let line = format!(
                "{} ({place}): about {}, {}",
                model.model,
                super::kit::tokens(model.tokens),
                super::kit::many(model.calls, "step")
            );
            for line in wrap(&line, width) {
                lines.push(Line::styled(line, theme.muted));
            }
        }
    }
    if let Some(review) = &objective.review {
        let text = format!("review by another agent (advice, not proof): {review}");
        for line in wrap(&text, width) {
            lines.push(Line::styled(line, theme.muted));
        }
    }
    match objective.cost_ceiling() {
        Some((_, 0.0)) => {}
        Some((spent, cap)) => used.push_str(&format!(
            " {} cost at most about ${spent:.2} so far, ${cap:.2} in all",
            g.sep
        )),
        None => {}
    }
    for line in wrap(&used, width) {
        lines.push(Line::styled(line, theme.muted));
    }
    lines.push(Line::default());
    lines
}

fn changes_files(app: &App, direct: bool) -> (String, bool) {
    let name = &app.selected;
    let agent = app.agents.iter().find(|a| a.name == *name);
    let edits = agent.map(|agent| agent.edits);
    if edits == Some(protocol::Permission::Deny) {
        let off = format!("@{name} may not change files: you turned that off in permissions.");
        return (off, false);
    }
    let why = if app.bypassing() || app.bypassed_elsewhere() {
        "BYPASS is on".to_owned()
    } else if edits == Some(protocol::Permission::Allow) {
        format!("@{name} is set to edit without asking")
    } else if direct {
        "you chose this".to_owned()
    } else {
        let wait = "Nothing is written to your files until you apply it. You review the \
                    changes when the goal finishes.";
        return (wait.to_owned(), false);
    };
    let bypass = app.bypassing() || app.bypassed_elsewhere();
    let tested = app.workspace.as_ref().is_some_and(|w| w.test.is_some());
    if !bypass && !tested {
        let wait =
            format!("No test command is set, so a goal's changes wait for you, although {why}.");
        return (wait, false);
    }
    let when = if bypass {
        "when this finishes. Nothing waits for you."
    } else {
        "when this finishes only if your test passes and checks every part. Otherwise, and \
         for deletes and risky files, they wait for you."
    };
    let warning = format!(
        "WRITES WITHOUT REVIEW ({why}): @{name}'s changes go into your files {when} You can \
         undo it afterwards."
    );
    (warning, true)
}

pub(super) fn card(
    app: &App,
    rows: &Rows<'_>,
    goal: &str,
    chosen: usize,
    review: bool,
    direct: bool,
    room: usize,
) -> Vec<Line<'static>> {
    let mut lines = rows.prose(goal, Style::new());
    lines.push(Line::default());
    let (writes, warns) = changes_files(app, direct);
    let tone = match warns {
        true => rows.theme.error,
        false => rows.theme.attention,
    };
    lines.extend(rows.prose(&writes, tone));
    let tested = app.workspace.as_ref().is_some_and(|w| w.test.is_some());
    lines.push(rows.muted(match direct {
        true => "alt+w  wait for my review instead",
        false if tested => "alt+w  write without review when your test checks every part",
        false => "writing without review needs a test command (/settings)",
    }));
    lines.push(Line::default());
    let Some(model) = app.model() else {
        return lines;
    };
    let mut choices = Vec::new();
    for (index, preset) in protocol::Preset::ALL.iter().enumerate() {
        let label = format!(" {} ", preset.label());
        let style = if index == chosen {
            rows.theme.selected
        } else {
            rows.theme.muted
        };
        choices.push(Span::styled(label, style));
        choices.push(Span::raw("  "));
    }
    lines.push(Line::from(choices));
    lines.push(Line::default());
    let budget = protocol::Preset::ALL[chosen].budget(model);
    let calls = budget
        .calls
        .map_or("no limit".to_owned(), |c| c.to_string());
    for line in [
        format!("up to {calls} steps"),
        format!(
            "reads and writes up to about {}",
            super::kit::tokens(budget.tokens)
        ),
        if budget.grows {
            "up to 4 times more while it keeps finishing parts".to_owned()
        } else {
            "stops and asks you when it reaches a limit".to_owned()
        },
        format!("up to {} of working time", minutes(budget.active_secs)),
        format!("{} helpers at once", budget.helpers),
        if review {
            "another agent checks the result before it finishes".to_owned()
        } else {
            "no extra check by another agent".to_owned()
        },
    ] {
        lines.push(rows.row(false, &line));
    }
    lines.push(Line::default());
    let cost = match app.price() {
        _ if model.is_local() => "Runs on this computer.".to_owned(),
        protocol::Price::Paid { input, output } => format!(
            "Costs at most about ${:.2}, an estimate from the prices your provider lists.",
            budget.tokens as f64 * input.max(output) as f64 / 1e12
        ),
        _ => String::new(),
    };
    let explained = lines.len();
    lines.extend(rows.prose(
        &format!(
            "@{} plans the work, asks helpers when it helps, and keeps going until it is done, \
             reaches a limit or needs you. Pause or stop it any time from the task page. {cost}",
            app.selected
        ),
        rows.theme.muted,
    ));
    let explained = explained..lines.len();
    for agent in &app.agents {
        if let Some(own) = &agent.model
            && agent.name != app.selected
            && (own.takes_outside_work || own.settings.place() == model.place())
        {
            let line = format!(
                "@{} may help, using {}",
                agent.name,
                own.settings.describe()
            );
            lines.extend(rows.prose(&line, rows.theme.muted));
        }
    }
    lines.push(Line::default());
    lines.push(rows.muted("enter start    left/right size    tab extra check    esc back"));
    if lines.len() > room {
        lines.drain(explained);
        lines.retain(|line| line.width() > 0);
        let hint = lines.pop();
        lines.truncate(room.saturating_sub(1));
        lines.extend(hint);
    }
    lines
}

pub(crate) fn grouped(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{}k", n / 1_000),
        n => n.to_string(),
    }
}

fn minutes(secs: u64) -> String {
    match secs / 60 {
        m if m >= 60 && m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}
