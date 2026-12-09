use super::{
    app::App,
    tasks::{condensed, label},
    theme::{Theme, fit, wrap},
};
use protocol::{ContextView, RunReport, state::RunState};
use ratatui::text::{Line, Span};

#[derive(Debug)]
pub(super) struct Inspected {
    pub report: Box<RunReport>,
    pub context: Option<Box<ContextView>>,
}

fn count(context: &ContextView, kinds: &[&str]) -> usize {
    context
        .blocks
        .iter()
        .filter(|b| kinds.contains(&b.kind.as_str()))
        .count()
}

fn meter(theme: &Theme, used: u64, budget: u64, width: usize) -> Line<'static> {
    let cells = width.min(24);
    let filled = (used.saturating_mul(cells as u64) / budget.max(1)).min(cells as u64) as usize;
    let filled = filled.max(usize::from(used > 0));
    Line::from(vec![
        Span::styled(theme.glyphs.underline.repeat(filled), theme.accent),
        Span::styled(
            theme.glyphs.rule.repeat(cells.saturating_sub(filled)),
            theme.border,
        ),
    ])
}

pub(super) fn validity(report: &RunReport) -> Option<(String, bool)> {
    let reason = report.reason.as_deref().unwrap_or("information changed");
    let how = match report.repairs.last() {
        Some(repair) => crate::output::repair_summary(repair),
        None if report.redone > 0 => "started over".to_owned(),
        None => String::new(),
    };
    match (report.run.status, report.redone) {
        (RunState::Completed, 0) => Some(("checked when accepted".to_owned(), true)),
        (RunState::Completed, _) => {
            Some((format!("{reason}; {how}, then checked and accepted"), true))
        }
        (RunState::Queued | RunState::Running | RunState::Waiting, 1..) => {
            Some((format!("{reason}; refreshing: {how}"), false))
        }
        (RunState::Failed, 1..) => Some((format!("{reason}; not accepted"), false)),
        _ => None,
    }
}

pub(super) fn lines(app: &App, theme: &Theme, width: usize) -> Vec<Line<'static>> {
    let Some(inspected) = &app.inspected else {
        return Vec::new();
    };
    let g = theme.glyphs;
    let report = &inspected.report;
    let run = &report.run;
    let row = |text: &str| Line::raw(fit(text, width, g.ellipsis));
    let head = |text: &'static str| Line::styled(text, theme.muted);
    let mut lines = vec![
        head("THIS TASK"),
        Line::styled(format!("@{}", run.agent), theme.accent),
    ];
    if let Some(workspace) = &app.workspace {
        lines.push(Line::styled(
            fit(
                &super::view::model_name(&workspace.model),
                width,
                g.ellipsis,
            ),
            theme.muted,
        ));
    }
    lines.push(row(run.waiting.as_deref().unwrap_or(label(run.status))));
    if let Some((text, good)) = validity(report) {
        let style = if good { theme.accent } else { theme.attention };
        lines.extend(
            wrap(&text, width)
                .into_iter()
                .map(|line| Line::styled(line, style)),
        );
    }
    let tools: Vec<(&str, bool)> = report
        .steps
        .iter()
        .filter(|s| s.label != "model call")
        .map(|s| (s.label.as_str(), s.status != "failed"))
        .collect();
    if !tools.is_empty() {
        lines.push(Line::default());
        lines.push(head("DID"));
        lines.extend(condensed(&tools).iter().take(5).map(|step| row(step)));
    }
    if !report.children.is_empty() {
        lines.push(Line::default());
        lines.push(head("HELPERS"));
        lines.extend(report.children.iter().take(4).map(|child| {
            row(&format!(
                "@{} {} {}",
                child.agent,
                g.sep,
                label(child.status)
            ))
        }));
    }
    if let Some(context) = &inspected.context {
        lines.push(Line::default());
        lines.push(head("GIVEN TO THE MODEL"));
        lines.push(meter(theme, context.estimated, context.budget, width));
        let used = match context.reported_input {
            Some(measured) => format!("{measured} of {} tokens", context.budget),
            None => format!("~{} of {} tokens", context.estimated, context.budget),
        };
        lines.push(row(&used));
        let given = format!(
            "{} file(s) {} {} memory note(s)",
            count(context, &["file"]),
            g.sep,
            count(context, &["rule", "note", "change"]),
        );
        lines.push(row(&given));
    }
    lines.push(Line::default());
    let keys = format!("/context details {} ctrl+b hide", g.sep);
    lines.push(Line::styled(fit(&keys, width, g.ellipsis), theme.muted));
    lines
}
