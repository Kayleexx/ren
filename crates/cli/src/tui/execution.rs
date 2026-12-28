use super::{
    app::{App, unfinished},
    kit,
    tasks::{Told, described, label, told},
    theme::{Theme, fit, wrap},
};
use protocol::{RepairStep, RepairView, RunReport, RunView, StepAction, state::RunState};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};

const CARD_STEPS: usize = 8;

fn outcome(theme: &Theme, action: StepAction, live: bool) -> (&'static str, &'static str, Style) {
    let (again, gone) = if theme.unicode {
        ("»", "×")
    } else {
        ("~", "x")
    };
    match action {
        StepAction::Kept => (theme.glyphs.done, "kept", theme.accent),
        StepAction::Redone if live => (again, "running again", theme.attention),
        StepAction::Redone => (again, "ran again", theme.attention),
        StepAction::Dropped => (gone, "thrown away", theme.muted),
    }
}

fn step_text(step: &RepairStep) -> String {
    if step.kind == "tool" {
        described(&step.label)
    } else {
        step.label.clone()
    }
}

fn cause(repair: &RepairView) -> String {
    if repair.changed.is_empty() {
        repair.reason.clone()
    } else {
        format!("{} changed while this ran", repair.changed.join("; "))
    }
}

fn totals(theme: &Theme, repair: &RepairView, width: usize) -> Vec<Line<'static>> {
    let most = repair.kept_tokens.max(repair.dropped_tokens).max(1);
    let cells = width.saturating_sub(44).min(22);
    [
        (
            "model work kept",
            repair.kept_calls,
            repair.kept_tokens,
            theme.accent,
        ),
        (
            "work thrown away",
            repair.dropped_calls,
            repair.dropped_tokens,
            theme.muted,
        ),
    ]
    .into_iter()
    .flat_map(|(name, calls, tokens, style)| {
        let numbers = format!(
            "{}, {}",
            super::kit::many(calls, "step"),
            super::kit::tokens(tokens)
        );
        if cells < 8 {
            let text = format!("{name}: {numbers}");
            return wrap(&text, width)
                .into_iter()
                .map(|line| Line::styled(line, theme.muted))
                .collect::<Vec<_>>();
        }
        let bar = kit::meter(theme, tokens, most, cells);
        let pad = cells - bar.chars().count();
        vec![Line::from(vec![
            Span::styled(format!("{name:<22}"), theme.muted),
            Span::styled(bar, style),
            Span::raw(" ".repeat(pad + 2)),
            Span::styled(numbers, theme.muted),
        ])]
    })
    .collect()
}

fn steps(
    theme: &Theme,
    repair: &RepairView,
    live: bool,
    width: usize,
    limit: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines: Vec<Line<'static>> = repair
        .steps
        .iter()
        .take(limit)
        .map(|step| {
            let (symbol, word, tone) = outcome(theme, step.action, live);
            let text = if step.action == StepAction::Dropped {
                theme.muted.add_modifier(Modifier::CROSSED_OUT)
            } else {
                Style::new()
            };
            let room = width.saturating_sub(17);
            Line::from(vec![
                Span::styled(format!("{symbol} "), tone),
                Span::styled(format!("{word:<14} "), tone),
                Span::styled(fit(&step_text(step), room, g.ellipsis), text),
            ])
        })
        .collect();
    if repair.steps.len() > limit {
        let more = format!("{} {} more steps", g.ellipsis, repair.steps.len() - limit);
        lines.push(Line::styled(more, theme.muted));
    }
    lines
}

pub(super) fn card(theme: &Theme, report: &RunReport, width: usize) -> Vec<Line<'static>> {
    let Some(repair) = report.repairs.last() else {
        return Vec::new();
    };
    let live = unfinished(report.run.status);
    let times = match report.repairs.len() {
        1 => "once".to_owned(),
        n => format!("{n} times"),
    };
    let title = match (repair.from_start, live) {
        (true, true) => "Starting over".to_owned(),
        (true, false) => format!("Started over {times}"),
        (false, true) => "Repairing".to_owned(),
        (false, false) => format!("Repaired {times}"),
    };
    let inner = width.saturating_sub(6).min(86);
    let diamond = if theme.unicode { "◆" } else { "*" };
    let mut body: Vec<Line<'static>> = wrap(
        &format!("{diamond} {title} {} {}", theme.glyphs.sep, cause(repair)),
        inner,
    )
    .into_iter()
    .map(|line| Line::styled(line, theme.attention))
    .collect();
    body.push(Line::default());
    if !repair.steps.is_empty() {
        body.extend(steps(theme, repair, live, inner, CARD_STEPS));
        body.push(Line::default());
    }
    body.extend(totals(theme, repair, inner));
    body.push(Line::styled("ctrl+l opens this in activity", theme.muted));
    let bar = if theme.unicode { "┃" } else { "|" };
    body.into_iter()
        .map(|line| {
            let mut spans = vec![Span::styled(format!("  {bar} "), theme.attention)];
            spans.extend(
                line.spans
                    .into_iter()
                    .map(|s| Span::styled(s.content, line.style.patch(s.style))),
            );
            Line::from(spans)
        })
        .collect()
}

fn step_mark(app: &App, theme: &Theme, status: &str) -> (&'static str, Style) {
    let g = theme.glyphs;
    match status {
        "succeeded" | "completed" => (g.done, theme.accent),
        "failed" => (g.failed, theme.error),
        "needs_resolution" => (g.alert, theme.attention),
        _ => (app.spin(theme, 0), theme.attention),
    }
}

fn same_work(a: &RunView, b: &RunView) -> bool {
    a.agent == b.agent && a.input == b.input
}

fn delegation(app: &App, theme: &Theme, report: &RunReport, width: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let repaired = !report.repairs.is_empty();
    let last = report.children.len().saturating_sub(1);
    report
        .children
        .iter()
        .enumerate()
        .map(|(index, child)| {
            let replaced = repaired
                && report
                    .children
                    .iter()
                    .any(|other| same_work(other, child) && other.created_at > child.created_at);
            let again = repaired
                && report
                    .children
                    .iter()
                    .any(|other| same_work(other, child) && other.created_at < child.created_at);
            let elbow = match (theme.unicode, index == last) {
                (false, _) => "`- ",
                (true, true) => "└─ ",
                (true, false) => "├─ ",
            };
            let (symbol, tone) = if replaced {
                (if theme.unicode { "×" } else { "x" }, theme.muted)
            } else {
                super::sidebar::helper_mark(app, theme, child, index)
            };
            let note = match (replaced, again) {
                (true, _) => "superseded",
                (false, true) if !unfinished(child.status) => "ran again",
                _ => label(child.status),
            };
            let mut spans = vec![
                Span::styled(elbow, theme.muted),
                Span::styled(format!("{symbol} "), tone),
            ];
            if let Some(face) = app.face(theme, &child.agent) {
                spans.extend([face, Span::raw(" ")]);
            }
            spans.push(Span::styled(format!("@{} ", child.agent), theme.strong));
            let taken: usize = spans.iter().map(Span::width).sum();
            let room = width.saturating_sub(taken + note.len() + 2);
            let text = if replaced { theme.muted } else { Style::new() };
            spans.push(Span::styled(fit(&child.input, room, g.ellipsis), text));
            spans.push(Span::styled(format!("  {note}"), tone));
            Line::from(spans)
        })
        .collect()
}

pub(super) fn tree(
    app: &App,
    theme: &Theme,
    report: &RunReport,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let run = &report.run;
    let live = unfinished(run.status);
    let state = run.waiting.as_deref().unwrap_or(super::tasks::state(run));
    let state_style = match run.status {
        RunState::Failed => theme.error,
        _ => theme.muted,
    };
    let room = width.saturating_sub(run.agent.as_str().len() + 4);
    let state = fit(state, room, g.ellipsis);
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("@{}", run.agent), theme.accent),
        Span::styled(format!(" {} {state}", g.sep), state_style),
    ])];
    let tools: Vec<_> = report
        .steps
        .iter()
        .filter(|s| s.label != "model call" && !s.label.starts_with("delegate "))
        .collect();
    if report.repairs.is_empty() {
        for step in &tools {
            let (symbol, tone) = step_mark(app, theme, &step.status);
            lines.push(Line::from(vec![
                Span::styled(format!("{symbol} "), tone),
                Span::raw(fit(
                    &told(&step.label, Told::of(&step.status)),
                    width.saturating_sub(2),
                    g.ellipsis,
                )),
            ]));
            if let Some(why) = &step.why {
                let why = fit(&format!("  {why}"), width, g.ellipsis);
                lines.push(Line::styled(why, theme.attention));
            }
        }
    }
    lines.extend(delegation(app, theme, report, width));
    for (number, repair) in report.repairs.iter().enumerate() {
        lines.push(Line::default());
        let title = format!("REPAIR {} {} {}", number + 1, g.sep, cause(repair));
        lines.extend(
            wrap(&title, width)
                .into_iter()
                .map(|l| Line::styled(l, theme.attention)),
        );
        if repair.from_start {
            lines.push(Line::styled("started over", theme.muted));
        }
        let live = live && number + 1 == report.repairs.len();
        lines.extend(steps(theme, repair, live, width, repair.steps.len()));
        lines.extend(totals(theme, repair, width));
    }
    let spent = report.spent;
    if spent.model_calls > 0 {
        let mut text = format!(
            "{}, about {} read and written",
            super::kit::many(spent.model_calls, "step"),
            super::kit::tokens(spent.tokens)
        );
        if spent.wasted_calls > 0 {
            text.push_str(&format!(
                "; {}, about {}, did not end up in the answer",
                super::kit::many(spent.wasted_calls, "step"),
                super::kit::tokens(spent.wasted_tokens)
            ));
        }
        if let Some(note) = spent.unreported() {
            text.push_str("; ");
            text.push_str(&note);
        }
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|l| Line::styled(l, theme.muted)),
        );
    }
    lines
}
