use super::theme::{Theme, fit, wrap};
use crate::{output::visible, receipt};
use protocol::{DraftView, ReceiptItem};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

const LABEL: usize = 16;

/// What Ren flagged, in the order it is shown.
pub(super) fn pickable(view: &DraftView) -> Vec<usize> {
    let items = &view.receipt.items;
    (0..items.len())
        .filter(|at| !receipt::models(&items[*at]))
        .collect()
}

fn filled(text: &str, width: usize, style: Style) -> impl Iterator<Item = Line<'static>> {
    wrap(&visible(text), width)
        .into_iter()
        .map(move |line| Line::styled(line, style))
}

fn row(theme: &Theme, item: &ReceiptItem, picked: bool, width: usize) -> Vec<Line<'static>> {
    let cursor = if picked { theme.glyphs.pointer } else { " " };
    let style = match item.mark {
        Some(protocol::Mark::Serious) => theme.error,
        Some(protocol::Mark::Risk) => theme.attention,
        _ => Style::new(),
    };
    let indent = 5;
    let room = width.saturating_sub(indent + LABEL + 2);
    let text = wrap(&visible(&item.text), room);
    let by = receipt::said_by(item.basis);
    text.iter()
        .enumerate()
        .map(|(at, line)| {
            let (lead, label) = match at {
                0 => (format!("{cursor} {:<2} ", receipt::mark(item)), by),
                _ => (" ".repeat(indent), ""),
            };
            let gap = room.saturating_sub(Span::raw(line.as_str()).width()) + 2;
            Line::from(vec![
                Span::styled(lead, style),
                Span::styled(line.clone(), style),
                Span::raw(" ".repeat(gap)),
                Span::styled(label, theme.muted),
            ])
        })
        .collect()
}

/// Lines the sections take in full and shortened.
pub(super) fn heights(
    theme: &Theme,
    view: &DraftView,
    picked: Option<usize>,
    width: usize,
) -> (usize, usize) {
    let taken = |short| build(theme, view, picked, width, usize::MAX, short).len();
    (taken(false), taken(true))
}

/// The sections under the changed files. `room` is how many lines they may take.
pub(super) fn sections(
    theme: &Theme,
    view: &DraftView,
    picked: Option<usize>,
    width: usize,
    room: usize,
) -> Vec<Line<'static>> {
    let full = build(theme, view, picked, width, usize::MAX, false);
    if full.len() <= room {
        return full;
    }
    let marked = view.receipt.items.iter();
    let mut shown = marked.filter(|i| i.mark.is_some() && !i.skipped).count();
    let mut lines = build(theme, view, picked, width, shown, true);
    while lines.len() > room && shown > 1 {
        shown -= 1;
        lines = build(theme, view, picked, width, shown, true);
    }
    lines.truncate(room.max(2));
    lines
}

fn build(
    theme: &Theme,
    view: &DraftView,
    picked: Option<usize>,
    width: usize,
    most: usize,
    short: bool,
) -> Vec<Line<'static>> {
    let flagged = pickable(view);
    let at = picked.and_then(|n| flagged.get(n)).copied();
    let items = &view.receipt.items;
    let mut lines = Vec::new();
    if flagged.is_empty() {
        lines.push(Line::styled("Ren's checks flagged nothing", theme.muted));
    } else {
        lines.push(Line::styled("LOOK AT THESE", theme.muted));
        let from = at
            .and_then(|at| flagged.iter().position(|n| *n == at))
            .map_or(0, |found| (found + 1).saturating_sub(most));
        for n in flagged.iter().skip(from).take(most) {
            lines.extend(row(theme, &items[*n], at == Some(*n), width));
        }
        if flagged.len() > most {
            let more = format!("    and {} more to look at", flagged.len() - most);
            lines.push(Line::styled(more, theme.attention));
        }
    }
    let limits = match short {
        true => "    Not checked: whether it does what you asked".to_owned(),
        false => format!("    {} {}", receipt::LOOKED_FOR, receipt::NOT_CHECKED),
    };
    lines.extend(filled(&limits, width, theme.muted));
    if let Some(unread) = receipt::unread(view) {
        lines.extend(filled(&format!("    {unread}"), width, theme.muted));
    }
    let proofs = receipt::proofs(view);
    let listed = if short { 1 } else { 3 };
    for (proof, said) in proofs.iter().take(listed) {
        let style = if receipt::holds(view, proof) {
            Style::new()
        } else {
            theme.attention
        };
        let shown: Vec<String> = match (short, said.as_slice()) {
            (true, [first, rest @ ..]) => {
                let room = width.saturating_sub(9);
                let mut kept = vec![fit(&visible(first), room, theme.glyphs.ellipsis)];
                kept.extend_from_slice(rest);
                kept
            }
            _ => said.clone(),
        };
        for (line, text) in shown.iter().enumerate() {
            let head = match (line, receipt::tests(view, proof)) {
                (0, true) => "TESTS    ",
                (0, false) => "RAN      ",
                _ => "           ",
            };
            lines.extend(filled(&format!("{head}{text}"), width, style));
        }
    }
    if !short && proofs.len() > listed {
        let more = format!("         and {} more    d: all", proofs.len() - listed);
        lines.push(Line::styled(more, theme.muted));
    }
    if let Some(older) = receipt::older(view).filter(|_| !short) {
        lines.extend(filled(&format!("         {older}"), width, theme.muted));
    }
    let mut more = vec![receipt::account(view)];
    if short && proofs.len() > listed {
        more.push(format!("{} more run", proofs.len() - listed));
    }
    let account = format!("    {}    d: read", more.join(", "));
    lines.extend(filled(&account, width, theme.muted));
    let cost = format!("COST     {}", receipt::cost(&view.receipt.cost));
    lines.extend(filled(&cost, width, theme.muted));
    lines
}

/// The picked item or everything Ren saw, then the model's own notes.
pub(super) fn details(
    theme: &Theme,
    view: &DraftView,
    picked: Option<usize>,
    width: usize,
) -> Vec<Line<'static>> {
    let at = picked.and_then(|n| pickable(view).get(n).copied());
    let told = |lines: &mut Vec<Line<'static>>, item: &ReceiptItem| {
        let mut shown = item.clone();
        let skipped = if item.skipped { "skipped: " } else { "" };
        shown.text = format!("{skipped}{}", item.text);
        lines.extend(row(theme, &shown, false, width));
        for detail in receipt::details(item) {
            for text in wrap(&visible(&detail), width.saturating_sub(6)) {
                lines.push(Line::styled(format!("      {text}"), theme.muted));
            }
        }
    };
    let mut lines = Vec::new();
    let items = view.receipt.items.iter().enumerate();
    for (n, item) in items.clone().filter(|(_, item)| !receipt::models(item)) {
        if at.is_none_or(|at| at == n) {
            told(&mut lines, item);
        }
    }
    if at.is_none() {
        lines.extend(filled(receipt::LOOKED_FOR, width, theme.muted));
        lines.extend(filled(receipt::NOT_CHECKED, width, theme.muted));
        if let Some(unread) = receipt::unread(view) {
            lines.extend(filled(&unread, width, theme.muted));
        }
        lines.push(Line::default());
        for (_, said) in receipt::proofs(view) {
            for (line, text) in said.iter().enumerate() {
                let head = if line == 0 { "" } else { "  " };
                lines.extend(filled(&format!("{head}{text}"), width, Style::new()));
            }
        }
        if let Some(older) = receipt::older(view) {
            lines.extend(filled(&older, width, theme.muted));
        }
        let cost = receipt::cost(&view.receipt.cost);
        lines.extend(filled(&cost, width, theme.muted));
    }
    lines.push(Line::default());
    lines.push(Line::styled(receipt::ACCOUNT, theme.muted));
    let mut noted = items.filter(|(_, item)| receipt::models(item)).peekable();
    if noted.peek().is_none() {
        lines.push(Line::styled("the model noted nothing", theme.muted));
    }
    for (_, item) in noted {
        told(&mut lines, item);
    }
    lines
}
