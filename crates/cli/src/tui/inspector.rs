use super::theme::Theme;
use protocol::{ContextView, RunReport, state::RunState};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

#[derive(Debug)]
pub(super) struct Inspected {
    pub report: Box<RunReport>,
    pub context: Option<Box<ContextView>>,
}

pub(super) const PARTS: [&str; 4] = ["instructions", "conversation", "memory", "results"];

pub(super) fn part(kind: &str) -> usize {
    match kind {
        "instructions" | "tools" => 0,
        "conversation" | "summary" | "request" => 1,
        "rule" | "note" | "change" => 2,
        _ => 3,
    }
}

pub(super) fn totals(view: &ContextView) -> [u64; 4] {
    let mut sums = [0; 4];
    for block in &view.blocks {
        sums[part(&block.kind)] += u64::from(block.tokens);
    }
    sums
}

pub(super) fn kilo(tokens: u64) -> String {
    if tokens < 1000 {
        tokens.to_string()
    } else {
        format!("{:.1}k", tokens as f64 / 1000.0)
    }
}

pub(super) fn used(view: &ContextView) -> String {
    match view.reported_input {
        Some(measured) => format!("{} / {} tokens", kilo(measured), kilo(view.budget)),
        None => format!(
            "~{} / {} tokens, est.",
            kilo(view.estimated),
            kilo(view.budget)
        ),
    }
}

pub(super) fn styles(theme: &Theme) -> [Style; 4] {
    [theme.strong, theme.accent, theme.attention, theme.muted]
}

pub(super) fn glyph(theme: &Theme, part: usize) -> &'static str {
    let fills = if theme.unicode {
        ["█", "▓", "▒", "░"]
    } else {
        ["#", "=", "+", "-"]
    };
    fills[part]
}

pub(super) fn bar(theme: &Theme, view: &ContextView, cells: usize) -> Line<'static> {
    let budget = view.budget.max(1);
    let reserved = ((view.reserved_output * cells as u64).div_ceil(budget) as usize).min(cells);
    let room = cells - reserved;
    let styles = styles(theme);
    let mut spans = Vec::new();
    let mut taken = 0;
    for (index, tokens) in totals(view).into_iter().enumerate() {
        let want = (tokens * cells as u64).div_ceil(budget) as usize;
        let want = want.min(room - taken);
        if want > 0 {
            spans.push(Span::styled(
                glyph(theme, index).repeat(want),
                styles[index],
            ));
            taken += want;
        }
    }
    spans.push(Span::styled(
        theme.glyphs.rule.repeat(room - taken),
        theme.border,
    ));
    let dot = if theme.unicode { "·" } else { "." };
    spans.push(Span::styled(dot.repeat(reserved), theme.muted));
    Line::from(spans)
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
