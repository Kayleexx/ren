use super::theme::{Background, Theme, fit};
use protocol::MemoryKind;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) fn section(theme: &Theme, name: &str) -> Line<'static> {
    Line::styled(name.to_owned(), theme.muted)
}

pub(super) fn heading(theme: &Theme, name: &str, aside: &str, width: usize) -> Line<'static> {
    let gap = width.saturating_sub(Span::raw(name).width() + Span::raw(aside).width());
    if gap == 0 {
        return section(theme, name);
    }
    Line::from(vec![
        Span::styled(name.to_owned(), theme.muted),
        Span::raw(" ".repeat(gap)),
        Span::styled(aside.to_owned(), theme.muted),
    ])
}

pub(crate) fn many<N: std::fmt::Display + PartialEq + From<u8>>(count: N, word: &str) -> String {
    let plural = if count == N::from(1) { "" } else { "s" };
    format!("{count} {word}{plural}")
}

pub(crate) fn tokens_of(used: u64, total: u64) -> String {
    format!("{} of {}", super::objective::grouped(used), tokens(total))
}

pub(crate) fn tokens(count: u64) -> String {
    format!("{} tokens", super::objective::grouped(count))
}

pub(super) fn bar_glyph(theme: &Theme) -> &'static str {
    if theme.unicode { "▌" } else { "|" }
}

pub(super) fn row(
    theme: &Theme,
    chosen: bool,
    spans: Vec<Span<'static>>,
    width: usize,
) -> Line<'static> {
    let background = if chosen { theme.selected } else { Style::new() };
    let lead = if chosen {
        format!("{} ", bar_glyph(theme))
    } else {
        "  ".to_owned()
    };
    let mut out = vec![Span::styled(lead, theme.accent.bg_of(background))];
    let mut used = 2;
    for span in spans {
        let room = width.saturating_sub(used);
        if room == 0 {
            break;
        }
        let text = if span.width() > room {
            fit(&span.content, room, theme.glyphs.ellipsis)
        } else {
            span.content.into_owned()
        };
        let span = Span::styled(text, span.style.bg_of(background));
        used += span.width();
        out.push(span);
    }
    if chosen {
        out.push(Span::styled(
            " ".repeat(width.saturating_sub(used)),
            background,
        ));
    }
    Line::from(out)
}

pub(super) fn meter(theme: &Theme, part: u64, whole: u64, cells: usize) -> String {
    let filled = if whole == 0 {
        0
    } else {
        (part.min(whole) * cells as u64).div_ceil(whole) as usize
    };
    let full = if theme.unicode { "█" } else { "#" };
    full.repeat(filled.min(cells))
}

pub(super) fn kind(theme: &Theme, kind: MemoryKind) -> (&'static str, Style) {
    let (glyph, plain, index) = match kind {
        MemoryKind::Fact => ("◆", "*", 0),
        MemoryKind::Method => ("■", "#", 1),
        MemoryKind::Experience => ("◇", "~", 2),
    };
    let glyph = if theme.unicode { glyph } else { plain };
    (glyph, theme.kinds[index])
}

pub(super) fn divider(theme: &Theme, frame: &mut Frame<'_>, x: u16, area: Rect) {
    if x >= area.right() {
        return;
    }
    let bar = if theme.unicode { "│" } else { "|" };
    let column = vec![Line::styled(bar, theme.border); usize::from(area.height)];
    frame.render_widget(Paragraph::new(column), Rect::new(x, area.y, 1, area.height));
}

pub(super) struct Split {
    pub rail: Rect,
    pub main: Rect,
    pub joint: u16,
}

pub(super) fn split_rail(theme: &Theme, frame: &mut Frame<'_>, area: Rect, rail: u16) -> Split {
    let joint = area.x + rail.min(area.width.saturating_sub(1));
    divider(theme, frame, joint, area);
    let main_x = (joint + 3).min(area.right());
    Split {
        rail: Rect::new(
            area.x,
            area.y,
            joint.saturating_sub(area.x + 1),
            area.height,
        ),
        main: Rect::new(main_x, area.y, area.right() - main_x, area.height),
        joint,
    }
}
