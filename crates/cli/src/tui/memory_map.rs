use super::{
    app::Click,
    theme::{Theme, fit},
};
use protocol::{ConnectionClaim, ConnectionQuery};
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::collections::HashMap;

const SIDE: usize = 4;

pub(super) struct Map {
    pub lines: Vec<Line<'static>>,
    pub spots: Vec<(usize, u16, u16, Click)>,
}

fn focus(query: &ConnectionQuery, claims: &[ConnectionClaim]) -> Option<(String, String)> {
    if let Some(id) = &query.entity {
        return claims.iter().find_map(|c| {
            if &c.subject == id {
                Some((id.clone(), c.subject_label.clone()))
            } else if &c.object == id {
                Some((id.clone(), c.object_label.clone()))
            } else {
                None
            }
        });
    }
    if let Some(alias) = &query.alias {
        return claims.iter().find_map(|c| {
            if c.subject_label.eq_ignore_ascii_case(alias) {
                Some((c.subject.clone(), c.subject_label.clone()))
            } else if c.object_label.eq_ignore_ascii_case(alias) {
                Some((c.object.clone(), c.object_label.clone()))
            } else {
                None
            }
        });
    }
    let mut seen: HashMap<&str, (usize, &str)> = HashMap::new();
    for claim in claims {
        for (id, label) in [
            (&claim.subject, &claim.subject_label),
            (&claim.object, &claim.object_label),
        ] {
            seen.entry(id).or_insert((0, label)).0 += 1;
        }
    }
    let best = claims
        .iter()
        .flat_map(|c| [&c.subject, &c.object])
        .max_by_key(|id| (seen[id.as_str()].0, std::cmp::Reverse(id.as_str())))?;
    Some((best.clone(), seen[best.as_str()].1.to_owned()))
}

pub(super) fn build(
    theme: &Theme,
    query: &ConnectionQuery,
    claims: &[ConnectionClaim],
    chosen: usize,
    width: usize,
) -> Option<Map> {
    let (id, label) = focus(query, claims)?;
    let incoming: Vec<usize> = (0..claims.len())
        .filter(|&i| claims[i].object == id && claims[i].subject != id)
        .collect();
    let outgoing: Vec<usize> = (0..claims.len())
        .filter(|&i| claims[i].subject == id)
        .collect();
    let rows = incoming
        .len()
        .min(SIDE)
        .max(outgoing.len().min(SIDE))
        .max(1);
    let ellipsis = theme.glyphs.ellipsis;
    let (rail, bar, arrow, line) = if theme.unicode {
        ("│", "─", "▸", "─")
    } else {
        ("|", "-", ">", "-")
    };
    let centre = fit(&label, width / 3, ellipsis);
    let box_width = centre.chars().count() + 4;
    let side = width.saturating_sub(box_width + 2) / 2;
    if side < 14 {
        return None;
    }
    let mid = rows / 2;
    let mut map = Map {
        lines: Vec::new(),
        spots: Vec::new(),
    };
    for row in 0..rows {
        let mut spans: Vec<Span<'static>> = Vec::new();
        let mut at = 0usize;
        let left = incoming.get(row).copied();
        let right = outgoing.get(row).copied();
        let style = |claim: usize| -> Style {
            if claim == chosen {
                theme.accent
            } else {
                theme.strong
            }
        };
        let text_left = left.map(|i| {
            let claim = &claims[i];
            let predicate = claim.predicate.replace('_', " ");
            let whole = format!(
                "{} {line}{line} {predicate} {line}{arrow}",
                claim.subject_label
            );
            fit(&whole, side, ellipsis)
        });
        let pad = side.saturating_sub(text_left.as_ref().map_or(0, |t| t.chars().count()));
        spans.push(Span::raw(" ".repeat(pad)));
        at += pad;
        if let (Some(text), Some(i)) = (text_left, left) {
            let width = text.chars().count();
            map.spots
                .push((row, at as u16, width as u16, Click::Row(i)));
            spans.push(Span::styled(text, style(i)));
            at += width;
        }
        let joint = |links: &[usize]| match (links.is_empty(), row == mid) {
            (true, _) => " ",
            (false, true) => bar,
            (false, false) => rail,
        };
        spans.push(Span::styled(joint(&incoming), theme.border));
        at += 1;
        if row == mid {
            let boxed = if theme.unicode {
                let from = if incoming.is_empty() { "│" } else { "┤" };
                let to = if outgoing.is_empty() { "│" } else { "├" };
                format!("{from} {centre} {to}")
            } else {
                format!("[ {centre} ]")
            };
            at += boxed.chars().count();
            spans.push(Span::styled(boxed, theme.accent));
        } else {
            let gap = " ".repeat(box_width);
            at += box_width;
            spans.push(Span::raw(gap));
        }
        spans.push(Span::styled(joint(&outgoing), theme.border));
        at += 1;
        if let Some(i) = right {
            let claim = &claims[i];
            let predicate = claim.predicate.replace('_', " ");
            let whole = format!(
                "{line}{line} {predicate} {line}{arrow} {}",
                claim.object_label
            );
            let text = fit(&whole, side, ellipsis);
            let width = text.chars().count();
            map.spots
                .push((row, at as u16, width as u16, Click::Row(i)));
            spans.push(Span::styled(text, style(i)));
        }
        map.lines.push(Line::from(spans));
    }
    let hidden = incoming.len().saturating_sub(SIDE) + outgoing.len().saturating_sub(SIDE);
    if hidden > 0 {
        map.lines.push(Line::styled(
            format!("  {hidden} more links are in the list below"),
            theme.muted,
        ));
    }
    Some(map)
}
