use super::theme::{Theme, fit, wrap};
use crate::{output::visible, receipt};
use protocol::{DraftView, ReceiptItem};
use ratatui::{
    style::Style,
    text::{Line, Span},
};

const LABEL: usize = 10;

/// Items that can be picked, in the order they are shown.
pub(super) fn pickable(view: &DraftView) -> Vec<usize> {
    let items = &view.receipt.items;
    let marked = |item: &ReceiptItem| item.mark.is_some() && !item.skipped;
    let mut found: Vec<usize> = (0..items.len()).filter(|at| marked(&items[*at])).collect();
    found.extend((0..items.len()).filter(|at| items[*at].skipped));
    found
}

fn filled(text: &str, width: usize, style: Style) -> impl Iterator<Item = Line<'static>> {
    wrap(&visible(text), width)
        .into_iter()
        .map(move |line| Line::styled(line, style))
}

fn row(
    theme: &Theme,
    item: &ReceiptItem,
    picked: bool,
    head: Option<&str>,
    width: usize,
) -> Vec<Line<'static>> {
    let cursor = if picked { theme.glyphs.pointer } else { " " };
    let style = match item.mark {
        Some(protocol::Mark::Serious) => theme.error,
        Some(protocol::Mark::Risk) => theme.attention,
        _ => Style::new(),
    };
    let indent = if head.is_some() { 9 } else { 5 };
    let room = width.saturating_sub(indent + LABEL + 2);
    let text = wrap(&visible(&item.text), room);
    let by = receipt::said_by(item.basis);
    text.iter()
        .enumerate()
        .map(|(at, line)| {
            let (lead, label) = match at {
                0 => match head {
                    Some(head) => (format!("{head:<7}{cursor} "), by),
                    None => (format!("{cursor} {:<2} ", receipt::mark(item)), by),
                },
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

fn rest(view: &DraftView, also: &[String]) -> Option<String> {
    let (asked, more) = view
        .receipt
        .items
        .iter()
        .filter(|item| item.mark.is_none() && !item.skipped)
        .fold((0, 0), |(asked, more), item| match item.basis {
            protocol::Basis::You => (asked + 1, more),
            _ => (asked, more + 1),
        });
    let mut parts = Vec::new();
    if asked > 0 {
        parts.push(format!("{asked} you asked for"));
    }
    if more > 0 {
        parts.push(format!("{more} more"));
    }
    parts.extend_from_slice(also);
    (!parts.is_empty()).then(|| format!("{}    d: all", parts.join(", ")))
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
    let order = pickable(view);
    let at = picked.and_then(|n| order.get(n)).copied();
    let items = &view.receipt.items;
    let (skipped, marked): (Vec<usize>, Vec<usize>) =
        order.iter().partition(|n| items[**n].skipped);
    let mut lines = Vec::new();
    let heading = |text: &'static str| Line::styled(text, theme.muted);
    if !marked.is_empty() {
        lines.push(heading("LOOK AT THESE"));
        let from = at
            .and_then(|at| marked.iter().position(|n| *n == at))
            .map_or(0, |found| (found + 1).saturating_sub(most));
        for n in marked.iter().skip(from).take(most) {
            lines.extend(row(theme, &items[*n], at == Some(*n), None, width));
        }
        if marked.len() > most {
            let more = format!("    and {} more to look at", marked.len() - most);
            lines.push(Line::styled(more, theme.attention));
        }
    }
    let proofs = receipt::proofs(view);
    let listed = if short { 1 } else { 3 };
    let chosen = skipped.iter().copied().find(|n| at == Some(*n));
    let mut also = Vec::new();
    if short && chosen.is_none() && !skipped.is_empty() {
        also.push(format!("{} skipped", skipped.len()));
    }
    if short && proofs.len() > listed {
        also.push(format!("{} more run", proofs.len() - listed));
    }
    if let Some(rest) = rest(view, &also) {
        lines.extend(filled(&format!("    {rest}"), width, theme.muted));
    }
    let shown: Vec<usize> = match short {
        true => chosen.into_iter().collect(),
        false => skipped,
    };
    for (number, n) in shown.into_iter().enumerate() {
        let head = if number == 0 { "SKIPPED" } else { "" };
        lines.extend(row(theme, &items[n], at == Some(n), Some(head), width));
    }
    if !view.receipt.noted {
        lines.extend(filled(receipt::NOTHING_NOTED, width, theme.muted));
    }
    for (number, (proof, said)) in proofs.iter().take(listed).enumerate() {
        let proved = receipt::proved(view, proof);
        let style = if proved {
            Style::new()
        } else {
            theme.attention
        };
        let shown: Vec<String> = match (short, said.as_slice()) {
            (true, [first, .., last]) => {
                let room = width.saturating_sub(9);
                vec![
                    fit(&visible(first), room, theme.glyphs.ellipsis),
                    last.clone(),
                ]
            }
            _ => said.clone(),
        };
        for (line, text) in shown.iter().enumerate() {
            let head = match (number, line, proved) {
                (0, 0, true) => "PROVED   ",
                (0, 0, false) => "CHECKED  ",
                (_, 0, _) => "         ",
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
    let cost = format!("COST     {}", receipt::cost(&view.receipt.cost));
    lines.extend(filled(&cost, width, theme.muted));
    lines
}

/// The picked item with its reasons and quote, or everything.
pub(super) fn details(
    theme: &Theme,
    view: &DraftView,
    picked: Option<usize>,
    width: usize,
) -> Vec<Line<'static>> {
    let at = picked.and_then(|n| pickable(view).get(n).copied());
    let mut lines = Vec::new();
    for (n, item) in view.receipt.items.iter().enumerate() {
        if at.is_some_and(|at| at != n) {
            continue;
        }
        let skipped = if item.skipped { "skipped: " } else { "" };
        let mut shown = item.clone();
        shown.text = format!("{skipped}{}", item.text);
        lines.extend(row(theme, &shown, false, None, width));
        for detail in receipt::details(item) {
            for text in wrap(&visible(&detail), width.saturating_sub(6)) {
                lines.push(Line::styled(format!("      {text}"), theme.muted));
            }
        }
    }
    if at.is_some() {
        return lines;
    }
    if !view.receipt.noted {
        lines.extend(filled(receipt::NOTHING_NOTED, width, theme.muted));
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
    lines
}
