use super::{
    app::{App, unfinished},
    overlay::Rows,
    theme::{Theme, wrap},
};
use protocol::{ObjectiveView, RequirementState, RunView, state::RunState};
use ratatui::{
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
                },
            })
        }
        'y' if run.status == RunState::Completed && !objective.confirmed => Some(Confirm),
        _ => None,
    }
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
            None => ("done".to_owned(), theme.accent),
        },
        (Some(stop), _) => (stop.explain().to_owned(), theme.attention),
        _ if objective.active_helpers() > 0 => (
            format!("working with {} helper(s)", objective.active_helpers()),
            theme.muted,
        ),
        _ => ("working".to_owned(), theme.muted),
    };
    let revision = if objective.revision > 1 {
        format!(" (revision {})", objective.revision)
    } else {
        String::new()
    };
    lines.push(Line::from(vec![
        Span::styled(format!("objective{revision} "), theme.strong),
        Span::styled(state.0, state.1),
    ]));
    if let Some(detail) = &objective.stop_detail {
        for line in wrap(detail, width.saturating_sub(2)) {
            lines.push(Line::styled(format!("  {line}"), theme.muted));
        }
    }
    if objective.requirements.is_empty() {
        lines.push(Line::styled("  no requirements recorded yet", theme.muted));
    }
    for r in &objective.requirements {
        let (mark, tone) = match r.state {
            RequirementState::Pending if r.assignee.is_some() => (g.option, theme.accent),
            RequirementState::Done => (g.done, theme.accent),
            RequirementState::Pending => (g.option, theme.muted),
            RequirementState::Blocked => (g.alert, theme.attention),
            RequirementState::Dropped => ("-", theme.muted),
        };
        let mut how = match (&r.assignee, r.support) {
            _ if r.removed => "removed by you".to_owned(),
            (Some(agent), _) => format!("@{agent} is working on it"),
            (None, Some(support)) => support.label().to_owned(),
            (None, None) => r.state.as_str().to_owned(),
        };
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
    let spent = objective.spent;
    let budget = objective.budget;
    let calls = budget
        .calls
        .map_or(format!("{} model calls", spent.calls), |c| {
            format!("{} of {c} model calls", spent.calls)
        });
    let mut used = format!(
        "used {} of {} tokens {} {calls} {} {} of {} min working",
        spent.tokens,
        budget.tokens,
        g.sep,
        g.sep,
        spent.active_secs / 60,
        budget.active_secs / 60,
    );
    if spent.cached_tokens > 0 {
        used.push_str(&format!(
            " {} {} tokens reused from cache",
            g.sep, spent.cached_tokens
        ));
    }
    if spent.uncertain_tokens > 0 {
        used.push_str(&format!(
            " {} {} counted for calls that were cut off",
            g.sep, spent.uncertain_tokens
        ));
    }
    if spent.unreported_calls > 0 {
        used.push_str(&format!(
            " {} {} call(s) estimated",
            g.sep, spent.unreported_calls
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
                "{} ({place}): {} tokens, {} calls",
                model.model, model.tokens, model.calls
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
            " {} at most ${spent:.2} of at most ${cap:.2}",
            g.sep
        )),
        None => used.push_str(&format!(" {} cost unknown", g.sep)),
    }
    for line in wrap(&used, width) {
        lines.push(Line::styled(line, theme.muted));
    }
    lines.push(Line::default());
    lines
}

pub(super) fn card(
    app: &App,
    rows: &Rows<'_>,
    goal: &str,
    chosen: usize,
    review: bool,
) -> Vec<Line<'static>> {
    let mut lines = rows.prose(goal, Style::new());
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
        format!("up to {} tokens", grouped(budget.tokens)),
        format!("up to {calls} model calls"),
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
    let cost = if model.is_local() {
        "Runs on this computer."
    } else {
        "The limit is in tokens; the task page shows the most it can cost when the provider lists prices."
    };
    lines.extend(rows.prose(
        &format!(
            "@{} plans the work, asks helpers when it helps, and keeps going until it is done, \
             runs out of budget or needs you. Pause, raise or stop it from the task page. {cost}",
            app.selected
        ),
        rows.theme.muted,
    ));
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
    lines.push(rows.muted("left/right budget    tab review    enter start    esc back"));
    lines
}

fn grouped(n: u64) -> String {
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
