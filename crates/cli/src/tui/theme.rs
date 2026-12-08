//! The midnight palette, glyphs with ASCII fallbacks, the mascot and shared drawing pieces.

use super::{
    avatar::{self, Mood},
    markdown,
    pet::{self, Pose},
    pixel::{self, Grid, Ink},
    prefs::ThemeName,
};
use crate::output::clean;
use protocol::Avatar;
use ratatui::{
    Frame,
    layout::Rect,
    style::{Color, Modifier, Style},
    symbols::border,
    text::{Line, Span},
    widgets::Block,
};
use std::cell::{Cell, RefCell};
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Debug)]
pub(super) struct Glyphs {
    pub pointer: &'static str,
    pub option: &'static str,
    pub online: &'static str,
    pub offline: &'static str,
    pub done: &'static str,
    pub enter: &'static str,
    pub arrows: &'static str,
    pub rule: &'static str,
    pub underline: &'static str,
    pub bullet: &'static str,
    pub sep: &'static str,
    pub ellipsis: &'static str,
    border: border::Set<'static>,
}

const UNICODE: Glyphs = Glyphs {
    pointer: "❯",
    option: "○",
    online: "●",
    offline: "○",
    done: "✓",
    enter: "↩",
    arrows: "↑↓",
    rule: "─",
    underline: "━",
    bullet: "›",
    sep: "·",
    ellipsis: "…",
    border: border::ROUNDED,
};

const ASCII: Glyphs = Glyphs {
    pointer: ">",
    option: "o",
    online: "*",
    offline: "o",
    done: "+",
    enter: "",
    arrows: "up/down",
    rule: "-",
    underline: "=",
    bullet: "-",
    sep: "-",
    ellipsis: "...",
    border: border::Set {
        top_left: "+",
        top_right: "+",
        bottom_left: "+",
        bottom_right: "+",
        vertical_left: "|",
        vertical_right: "|",
        horizontal_top: "-",
        horizontal_bottom: "-",
    },
};

#[derive(Debug)]
pub(super) struct Theme {
    pub base: Style,
    pub strong: Style,
    pub accent: Style,
    pub muted: Style,
    pub attention: Style,
    pub error: Style,
    /// Raised areas: the composer and panels.
    pub surface: Style,
    /// The chosen row of a list.
    pub selected: Style,
    pub border: Style,
    pub glyphs: &'static Glyphs,
    pub unicode: bool,
    home: Option<String>,
    /// Set when a draw includes the mascot, so only a visible cat keeps a timer.
    pub drew: Cell<bool>,
    pub seat: Cell<Option<Rect>>,
    pub due: Cell<Option<u64>>,
    mono: bool,
    exact: bool,
    coats: [Style; Avatar::CREATURES as usize],
    pub cache: RefCell<markdown::Cache>,
}

impl Theme {
    pub(super) fn detect(
        name: ThemeName,
        no_color: bool,
        env: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()))
            .unwrap_or_default()
            .to_ascii_uppercase();
        let unicode = locale.contains("UTF-8") || locale.contains("UTF8");
        let glyphs = if unicode { &UNICODE } else { &ASCII };
        let home = env("HOME").filter(|h| h.len() > 1);
        let plain = Style::new();
        let bold = plain.add_modifier(Modifier::BOLD);
        if no_color || name == ThemeName::Mono || env("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            // Weight and glyphs carry the distinctions that color would.
            return Self {
                base: plain,
                strong: bold,
                accent: bold,
                muted: plain.add_modifier(Modifier::DIM),
                attention: bold,
                error: bold,
                surface: plain,
                selected: bold,
                border: plain.add_modifier(Modifier::DIM),
                glyphs,
                unicode,
                home,
                drew: Cell::new(false),
                seat: Cell::new(None),
                due: Cell::new(None),
                mono: true,
                exact: false,
                coats: [bold; Avatar::CREATURES as usize],
                cache: RefCell::default(),
            };
        }
        let exact = name != ThemeName::Terminal
            && env("COLORTERM").is_some_and(|v| v.contains("truecolor") || v.contains("24bit"));
        let rgb = |value: u32| {
            let [_, r, g, b] = value.to_be_bytes();
            Color::Rgb(r, g, b)
        };
        // Text, canvas, accent, muted, attention, error, surface, selected, border.
        let hex: [u32; 9] = if name == ThemeName::Light {
            [
                0x001B_1E20,
                0x00F6_F7F4,
                0x003F_6B1F,
                0x005F_676A,
                0x008A_5A00,
                0x00A3_3A3A,
                0x00EC_EEE9,
                0x00E0_EBD3,
                0x00CD_D2CC,
            ]
        } else {
            [
                0x00E4_E7E5,
                0x0010_1112,
                0x00C9_F49B,
                0x0085_8D90,
                0x00E4_BD77,
                0x00D9_8A8A,
                0x001B_1E20,
                0x0021_2920,
                0x0033_383B,
            ]
        };
        let fg = |index: usize, named: Color| plain.fg(if exact { rgb(hex[index]) } else { named });
        // Backgrounds are only drawn with exact colors; 16-color approximations clash.
        let bg = |index: usize| {
            if exact {
                plain.bg(rgb(hex[index]))
            } else {
                plain
            }
        };
        let base = fg(0, Color::Reset).patch(bg(1));
        Self {
            base,
            strong: base.add_modifier(Modifier::BOLD),
            accent: fg(2, Color::Green),
            muted: fg(3, Color::DarkGray),
            attention: fg(4, Color::Yellow),
            error: fg(5, Color::Red),
            surface: bg(6),
            selected: bg(7),
            border: fg(8, Color::DarkGray),
            glyphs,
            unicode,
            home,
            drew: Cell::new(false),
            seat: Cell::new(None),
            due: Cell::new(None),
            mono: false,
            exact,
            coats: coats(name == ThemeName::Light, exact).map(|colour| plain.fg(colour)),
            cache: RefCell::default(),
        }
    }

    pub(super) fn seat(&self, cat: Rect, within: Rect) {
        // A cell of slack so a near miss still counts.
        let target = Rect::new(
            cat.x.saturating_sub(1),
            cat.y.saturating_sub(1),
            cat.width + 2,
            cat.height + 2,
        );
        self.seat.set(Some(target.intersection(within)));
    }

    pub(super) fn next_frame(&self) {
        self.drew.set(false);
        self.seat.set(None);
        self.due.set(None);
        self.cache.borrow_mut().next_frame();
    }

    fn coat(&self, avatar: Avatar) -> Style {
        self.coats[usize::from(avatar.creature % Avatar::CREATURES)]
    }

    fn soon(&self, due: Option<u64>) {
        self.due
            .set([self.due.get(), due].into_iter().flatten().min());
    }

    // Without colour everything drawn is solid and holes stay holes.
    fn tint(&self, ink: Ink, coat: Style) -> Option<Color> {
        let coat = coat.fg.unwrap_or(Color::Reset);
        let pick = |rgb: (u8, u8, u8), named: Color| {
            if self.exact {
                Color::Rgb(rgb.0, rgb.1, rgb.2)
            } else {
                named
            }
        };
        if self.mono {
            return (ink != Ink::Empty).then_some(Color::Reset);
        }
        Some(match ink {
            Ink::Empty => return None,
            Ink::Coat => coat,
            Ink::Shade => match coat {
                Color::Rgb(r, g, b) => {
                    let dim = |v: u8| (u16::from(v) * 3 / 5) as u8;
                    Color::Rgb(dim(r), dim(g), dim(b))
                }
                _ => Color::DarkGray,
            },
            Ink::Pink => pick((0xE8, 0x8F, 0xA8), Color::LightRed),
            Ink::Tear => pick((0x7F, 0xB8, 0xF5), Color::LightBlue),
        })
    }

    pub(super) fn paint(&self, grid: &Grid, coat: Style) -> Vec<Line<'static>> {
        grid.chunks(2)
            .map(|pair| {
                let spans = (0..pair[0].len())
                    .map(|x| {
                        let top = self.tint(pair[0][x], coat);
                        let bottom = pair.get(1).and_then(|row| self.tint(row[x], coat));
                        let plain = Style::new();
                        match (top, bottom) {
                            (None, None) => Span::raw(" "),
                            (Some(top), None) => Span::styled("▀", plain.fg(top)),
                            (None, Some(bottom)) => Span::styled("▄", plain.fg(bottom)),
                            (Some(top), Some(bottom)) if top == bottom => {
                                Span::styled("█", plain.fg(top))
                            }
                            (Some(top), Some(bottom)) => {
                                Span::styled("▀", plain.fg(top).bg(bottom))
                            }
                        }
                    })
                    .collect::<Vec<_>>();
                Line::from(spans)
            })
            .collect()
    }

    pub(super) fn face(&self, avatar: Avatar, mood: Mood, clock: Option<u64>) -> Span<'static> {
        let (text, due) = avatar::face(avatar, mood, clock, self.unicode);
        self.soon(due);
        Span::styled(text, self.coat(avatar))
    }

    // Four rows when small, eight when large, with the state mark beside the first.
    pub(super) fn portrait(
        &self,
        avatar: Avatar,
        mood: Mood,
        clock: Option<u64>,
        changed: Option<u64>,
        large: bool,
    ) -> Vec<Line<'static>> {
        let width = if large {
            avatar::LARGE_WIDTH
        } else {
            avatar::SMALL_WIDTH
        };
        if !self.unicode {
            let blank = || Line::raw(" ".repeat(width + 2));
            let face = self.face(avatar, mood, clock);
            let pad = Span::raw(" ".repeat(width + 2 - face.width()));
            let mut lines = vec![Line::from(vec![face, pad])];
            lines.resize_with(if large { 8 } else { 4 }, blank);
            return lines;
        }
        let portrait = avatar::portrait(avatar, mood, clock, changed, large);
        self.soon(portrait.due);
        let mut lines = self.paint(&portrait.grid, self.coat(avatar));
        for (number, line) in lines.iter_mut().enumerate() {
            let mark = if number == 0 { portrait.mark } else { ' ' };
            line.spans
                .push(Span::styled(format!(" {mark}"), self.muted));
        }
        lines
    }

    /// `/home/me/x` reads as `~/x`.
    pub(super) fn path(&self, path: &std::path::Path) -> String {
        let text = clean(&path.display().to_string());
        match &self.home {
            Some(home) => match text.strip_prefix(home) {
                Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("~{rest}"),
                _ => text,
            },
            None => text,
        }
    }

    pub(super) fn mascot(&self, pose: Pose) -> Vec<Line<'static>> {
        self.drew.set(true);
        if !self.unicode {
            return pet::ascii(pose)
                .into_iter()
                .map(|row| Line::from(Span::styled(row, self.accent)))
                .collect();
        }
        let mut lines = self.paint(&pet::pixels(pose), self.accent);
        self.mark(&mut lines, pose, 1);
        lines
    }

    /// The mascot at twice the size, for large screens.
    pub(super) fn mascot_large(&self, pose: Pose) -> Vec<Line<'static>> {
        if !self.unicode {
            return self.mascot(pose);
        }
        self.drew.set(true);
        let mut lines = self.paint(&pixel::doubled(&pet::pixels(pose)), self.accent);
        self.mark(&mut lines, pose, 2);
        lines
    }

    // Hearts, question marks and the like, written over the cells of the picture.
    fn mark(&self, lines: &mut [Line<'static>], pose: Pose, scale: usize) {
        for (row, column, text) in pet::marks(pose) {
            let style = match text {
                "♥" => Style::new().fg(self.tint(Ink::Pink, self.accent).unwrap_or(Color::Reset)),
                _ => self.accent,
            };
            let Some(line) = lines.get_mut(row * scale) else {
                continue;
            };
            let at = (column * scale).min(line.spans.len().saturating_sub(1));
            for (offset, c) in text.chars().enumerate() {
                if let Some(span) = line.spans.get_mut(at + offset) {
                    *span = Span::styled(c.to_string(), style.add_modifier(Modifier::BOLD));
                }
            }
        }
    }

    /// A rounded frame; returns the area inside it, padded by one column.
    pub(super) fn panel(&self, frame: &mut Frame<'_>, area: Rect, style: Style) -> Rect {
        let block = Block::bordered()
            .border_set(self.glyphs.border)
            .border_style(self.border.patch(style))
            .style(style);
        let inner = block.inner(area);
        frame.render_widget(block, area);
        Rect::new(
            inner.x + 1,
            inner.y,
            inner.width.saturating_sub(2),
            inner.height,
        )
    }

    pub(super) fn rule(&self, width: u16) -> Line<'static> {
        Line::styled(self.glyphs.rule.repeat(usize::from(width)), self.border)
    }

    /// A headline beside the mascot, or alone when there is no room for it.
    pub(super) fn hero(
        &self,
        pose: Pose,
        title: &str,
        subtitle: &str,
        width: u16,
    ) -> Vec<Line<'static>> {
        let title = Line::styled(title.to_owned(), self.strong);
        let subtitle = Line::styled(subtitle.to_owned(), self.muted);
        if usize::from(width) < 16 + title.width().max(subtitle.width()) {
            return vec![title, subtitle];
        }
        let mut lines = self.mascot(pose);
        for (line, text) in lines.iter_mut().skip(2).zip([title, subtitle]) {
            line.spans.push(Span::raw("   "));
            line.spans.push(Span::styled(text.to_string(), text.style));
        }
        lines
    }

    /// A list entry as a title with an optional description, tinted when chosen.
    pub(super) fn choice(
        &self,
        selected: bool,
        title: &str,
        description: &str,
        width: u16,
    ) -> Vec<Line<'static>> {
        let (mark, style, title_style) = if selected {
            (self.glyphs.pointer, self.selected, self.accent)
        } else {
            (self.glyphs.option, Style::new(), self.strong)
        };
        let room = usize::from(width).saturating_sub(2);
        let pad = |text: &str| {
            let text = fit(text, room, self.glyphs.ellipsis);
            let used = Span::raw(text.as_str()).width();
            text + &" ".repeat(room.saturating_sub(used))
        };
        let mut lines = vec![Line::from(vec![
            Span::styled(format!("{mark} "), title_style.bg_of(style)),
            Span::styled(pad(title), title_style.bg_of(style)),
        ])];
        if !description.is_empty() {
            lines.push(Line::from(vec![
                Span::styled("  ", self.muted.bg_of(style)),
                Span::styled(pad(description), self.muted.bg_of(style)),
            ]));
        }
        lines
    }
}

// One per creature, in the order of `creatures::ALL`.
fn coats(light: bool, exact: bool) -> [Color; Avatar::CREATURES as usize] {
    if !exact {
        return [
            Color::Green,
            Color::Magenta,
            Color::Yellow,
            Color::Cyan,
            Color::Yellow,
            Color::Blue,
            Color::Red,
            Color::Magenta,
        ];
    }
    let hex: [u32; 8] = if light {
        [
            0x3F_6B1F, 0x7A_4A88, 0x7A_5530, 0x0F_6B5E, 0x6E_5F10, 0x2F_5488, 0x99_5200, 0xA3_3A62,
        ]
    } else {
        [
            0xC8_F49A, 0xD3_B5DA, 0xD5_B89A, 0x8E_D4C7, 0xD3_C68D, 0xB3_C8E6, 0xE4_B07A, 0xE4_A4B9,
        ]
    };
    hex.map(|value| {
        let [_, r, g, b] = value.to_be_bytes();
        Color::Rgb(r, g, b)
    })
}

pub(super) trait Background {
    fn bg_of(self, other: Style) -> Style;
}

impl Background for Style {
    /// This style over the background and weight of `other`.
    fn bg_of(self, other: Style) -> Style {
        let mut style = self.add_modifier(other.add_modifier);
        style.bg = other.bg.or(style.bg);
        style
    }
}

/// `left` and `right` at the two ends of a row. The right side is dropped when both do not fit.
pub(super) fn ends(
    mut left: Vec<Span<'static>>,
    right: Vec<Span<'static>>,
    width: u16,
) -> Line<'static> {
    let size = |spans: &[Span<'_>]| spans.iter().map(Span::width).sum::<usize>();
    let gap = usize::from(width).checked_sub(size(&left) + size(&right));
    if let Some(gap) = gap.filter(|gap| *gap > 0) {
        left.push(Span::raw(" ".repeat(gap)));
        left.extend(right);
    }
    Line::from(left)
}

/// One line of at most `width` cells.
pub(super) fn fit(text: &str, width: usize, ellipsis: &str) -> String {
    let flat = clean(text).replace('\n', " ");
    if Span::raw(flat.as_str()).width() <= width {
        return flat;
    }
    let room = width.saturating_sub(ellipsis.chars().count());
    let mut out = String::new();
    let mut used = 0;
    for grapheme in flat.graphemes(true) {
        used += Span::raw(grapheme).width();
        if used > room {
            break;
        }
        out.push_str(grapheme);
    }
    out + ellipsis
}

/// Wraps to `width` cells, breaking long words.
pub(super) fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for paragraph in clean(text).split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for word in paragraph.split_inclusive(' ') {
            let size = Span::raw(word).width();
            if used + size > width && used > 0 {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            if size > width {
                for grapheme in word.graphemes(true) {
                    let size = Span::raw(grapheme).width();
                    if used + size > width {
                        lines.push(std::mem::take(&mut current));
                        used = 0;
                    }
                    current.push_str(grapheme);
                    used += size;
                }
            } else {
                current.push_str(word);
                used += size;
            }
        }
        lines.push(current);
    }
    lines
}

/// The slice of a list to show so that `index` stays visible.
pub(super) fn window(index: usize, len: usize, room: usize) -> Range<usize> {
    let room = room.max(1);
    let start = (index + 1).saturating_sub(room);
    start..len.min(start + room)
}
