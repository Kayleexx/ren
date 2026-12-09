use super::{
    app::{App, unfinished},
    tasks::{described, label},
    theme::{Theme, fit, wrap},
};
use crate::output;
use protocol::{RepairView, RunReport, RunView, StepAction, state::RunState};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

fn counts(repair: &RepairView) -> (usize, usize, usize) {
    let mut found = (0, 0, 0);
    for step in repair.steps.iter().filter(|s| s.kind != "model") {
        match step.action {
            StepAction::Kept => found.0 += 1,
            StepAction::Redone => found.1 += 1,
            StepAction::Dropped => found.2 += 1,
        }
    }
    found
}

pub(super) fn card(theme: &Theme, report: &RunReport, width: usize) -> Vec<Line<'static>> {
    let Some(repair) = report.repairs.last() else {
        return Vec::new();
    };
    let (kept, redone, dropped) = counts(repair);
    let live = unfinished(report.run.status);
    let title = match (repair.from_start, live) {
        (true, true) => "started over, refreshing",
        (true, false) => "started over",
        (false, true) => "selective repair, refreshing",
        (false, false) => "selective repair",
    };
    let cause = if repair.changed.is_empty() {
        format!("{}.", repair.reason)
    } else {
        format!("{} changed while this ran.", repair.changed.join("; "))
    };
    let mut body = vec![cause];
    if !repair.from_start {
        body.push(format!(
            "{kept} preserved {} {redone} recomputed {} {dropped} superseded",
            theme.glyphs.sep, theme.glyphs.sep
        ));
    }
    body.push(output::repair_totals(repair));
    let (tl, tr, bl, br, side, flat) = if theme.unicode {
        ("╭", "╮", "╰", "╯", "│", "─")
    } else {
        ("+", "+", "+", "+", "|", "-")
    };
    let wide = width.clamp(24, 72);
    let inner = wide - 6;
    let edge = theme.attention;
    let rule = |left: &str, right: &str, text: &str| {
        let used = text.chars().count() + 3;
        Line::styled(
            format!(
                "  {left}{flat} {text} {}{right}",
                flat.repeat(wide.saturating_sub(used + 4))
            ),
            edge,
        )
    };
    let mut lines = vec![rule(
        tl,
        tr,
        &format!("{} {title}", if theme.unicode { "◆" } else { "~" }),
    )];
    for text in body {
        for part in wrap(&text, inner) {
            let pad = inner.saturating_sub(part.chars().count());
            lines.push(Line::from(vec![
                Span::styled(format!("  {side} "), edge),
                Span::raw(part),
                Span::raw(" ".repeat(pad)),
                Span::styled(format!(" {side}"), edge),
            ]));
        }
    }
    lines.push(Line::styled(
        format!("  {bl}{}{br}", flat.repeat(wide.saturating_sub(4))),
        edge,
    ));
    lines
}

fn mark(app: &App, theme: &Theme, action: StepAction, live: bool) -> (&'static str, Style) {
    let (redo, drop) = if theme.unicode {
        ("◇", "×")
    } else {
        ("~", "x")
    };
    match action {
        StepAction::Kept => (theme.glyphs.done, theme.accent),
        StepAction::Redone if live => (app.spin(theme, 1), theme.attention),
        StepAction::Redone => (redo, theme.attention),
        StepAction::Dropped => (drop, theme.muted),
    }
}

fn child_mark(app: &App, theme: &Theme, run: &RunView) -> (&'static str, Style) {
    super::sidebar::helper_mark(app, theme, run, 0)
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

struct Row {
    mark: &'static str,
    tone: Style,
    text: String,
    note: String,
}

pub(super) fn tree(
    app: &App,
    theme: &Theme,
    report: &RunReport,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let run = &report.run;
    let mut rows: Vec<Row> = Vec::new();
    let mut shown: Vec<&RunView> = Vec::new();
    let live = unfinished(run.status);
    if let Some(repair) = report.repairs.last() {
        let mut crossed = false;
        for step in repair.steps.iter().filter(|s| s.kind != "model") {
            if !crossed && step.action != StepAction::Kept {
                crossed = true;
                let why = repair
                    .changed
                    .first()
                    .map_or(repair.reason.as_str(), String::as_str);
                rows.push(Row {
                    mark: if theme.unicode { "◆" } else { "*" },
                    tone: theme.attention,
                    text: format!("repair boundary: {why}"),
                    note: String::new(),
                });
            }
            let (symbol, tone) = mark(app, theme, step.action, live);
            let child = (step.kind == "helper")
                .then(|| {
                    report
                        .children
                        .iter()
                        .find(|c| step.label.starts_with(&format!("@{}:", c.agent)))
                })
                .flatten();
            let mut note = output::action_word(step.action).to_owned();
            if let Some(child) = child {
                shown.push(child);
                if step.action == StepAction::Redone {
                    note = format!("recomputed {} {}", g.sep, label(child.status));
                }
            }
            let text = if step.kind == "tool" {
                described(&step.label)
            } else {
                step.label.clone()
            };
            rows.push(Row {
                mark: symbol,
                tone,
                text,
                note,
            });
        }
    } else {
        for step in report
            .steps
            .iter()
            .filter(|s| s.label != "model call" && !s.label.starts_with("delegate "))
        {
            let (symbol, tone) = step_mark(app, theme, &step.status);
            rows.push(Row {
                mark: symbol,
                tone,
                text: described(&step.label),
                note: String::new(),
            });
        }
    }
    for child in report
        .children
        .iter()
        .filter(|c| !shown.iter().any(|s| s.id == c.id))
    {
        let (symbol, tone) = child_mark(app, theme, child);
        rows.push(Row {
            mark: symbol,
            tone,
            text: format!("@{}: {}", child.agent, child.input),
            note: label(child.status).to_owned(),
        });
    }
    let head = Span::styled(format!("@{}", run.agent), theme.accent);
    let state = run.waiting.as_deref().unwrap_or(label(run.status));
    let state_style = match run.status {
        RunState::Failed => theme.error,
        _ => theme.muted,
    };
    let mut lines = vec![Line::from(vec![
        head,
        Span::styled(format!(" {} {state}", g.sep), state_style),
    ])];
    let last = rows.len().saturating_sub(1);
    for (index, row) in rows.iter().enumerate() {
        let elbow = match (theme.unicode, index == last) {
            (false, _) => "`- ",
            (true, true) => "└─ ",
            (true, false) => "├─ ",
        };
        let note = if row.note.is_empty() {
            String::new()
        } else {
            format!("  {}", row.note)
        };
        let room = width.saturating_sub(elbow.chars().count() + 2 + note.chars().count());
        lines.push(Line::from(vec![
            Span::styled(elbow, theme.muted),
            Span::styled(format!("{} ", row.mark), row.tone),
            Span::raw(fit(&row.text, room, g.ellipsis)),
            Span::styled(note, row.tone),
        ]));
    }
    if rows.is_empty() {
        lines.push(Line::styled("   nothing done yet", theme.muted));
    }
    let spent = report.spent;
    if spent.model_calls > 0 {
        let mut text = format!(
            "{} model call(s), {} tokens",
            spent.model_calls, spent.tokens
        );
        if spent.wasted_calls > 0 {
            text.push_str(&format!(
                "; {} call(s), {} tokens did not end up in the result",
                spent.wasted_calls, spent.wasted_tokens
            ));
        }
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|l| Line::styled(l, theme.muted)),
        );
    }
    lines
}
