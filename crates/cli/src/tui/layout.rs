//! How screens use the terminal: all of it, split in two when there is room.

use super::{
    pet::Pose,
    theme::{Theme, wrap},
};
use ratatui::{Frame, layout::Rect, style::Style, text::Line, widgets::Paragraph};

/// Longest comfortable line of prose.
pub(super) const READABLE: u16 = 110;
const SPLIT_WIDTH: u16 = 100;
const SPLIT_HEIGHT: u16 = 14;
/// At least the longest introduction line, so a new line never nudges the cat sideways.
const WORDS: u16 = 34;

/// The whole terminal, less a side margin that grows with it.
pub(super) fn inset(area: Rect) -> Rect {
    let margin = match area.width {
        0..60 => 1,
        60..120 => 2,
        _ => 4,
    };
    Rect::new(
        area.x + margin.min(area.width / 2),
        area.y,
        area.width.saturating_sub(margin * 2),
        area.height,
    )
}

/// An introduction column and a content column, when the area is wide enough for both.
pub(super) fn split(area: Rect) -> Option<(Rect, Rect)> {
    if area.width < SPLIT_WIDTH || area.height < SPLIT_HEIGHT {
        return None;
    }
    let side = area.width / 5 * 2;
    let gap = 4;
    Some((
        Rect::new(area.x, area.y, side, area.height),
        Rect::new(
            area.x + side + gap,
            area.y,
            area.width - side - gap,
            area.height,
        ),
    ))
}

/// The left edge of `area`, no wider than reads well.
pub(super) fn readable(area: Rect) -> Rect {
    Rect::new(area.x, area.y, area.width.min(READABLE), area.height)
}

/// Draws `lines` vertically centered, starting at the top if they do not fit.
pub(super) fn centered(frame: &mut Frame<'_>, area: Rect, lines: Vec<Line<'static>>) -> u16 {
    let used = lines
        .iter()
        .rposition(|l| l.width() > 0)
        .map_or(0, |last| last as u16 + 1);
    let top = area.height.saturating_sub(used) / 2;
    frame.render_widget(
        Paragraph::new(lines),
        Rect::new(area.x, area.y + top, area.width, area.height - top),
    );
    top
}

/// The mascot, a headline and a line of explanation, centered in a side column.
pub(super) fn introduction(
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    pose: Option<Pose>,
    title: &str,
    subtitle: &str,
) {
    let mut lines = Vec::new();
    let mut cat = None;
    if let Some(pose) = pose {
        // The large cat is 26 cells wide and, with its words, 14 rows tall.
        lines = if area.width >= 30 && area.height >= 16 {
            theme.mascot_large(pose)
        } else {
            theme.mascot(pose)
        };
        let width = lines.iter().map(Line::width).max().unwrap_or(0) as u16;
        cat = Some((width, lines.len() as u16));
        lines.push(Line::default());
    }
    let words = [(title, theme.strong), (subtitle, theme.muted)];
    let width = usize::from(area.width);
    for (text, style) in words {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|line| Line::styled(line, Style::new().patch(style))),
        );
    }
    // One left edge for cat and words, with the block in the middle of the column.
    let widest = (lines.iter().map(Line::width).max().unwrap_or(0) as u16).max(WORDS);
    let left = area.width.saturating_sub(widest) / 2;
    let area = Rect::new(area.x + left, area.y, area.width - left, area.height);
    let top = centered(frame, area, lines);
    if let Some((width, height)) = cat {
        theme.seat(Rect::new(area.x, area.y + top, width, height), area);
    }
}
