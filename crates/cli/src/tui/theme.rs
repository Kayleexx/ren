//! The midnight palette, glyphs with ASCII fallbacks, the mascot and shared drawing pieces.

use super::{
    avatar::{self, Mood},
    creatures, markdown,
    pet::{self, Pose},
    pixel::{Grid, Ink},
    prefs::ThemeName,
    small,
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
    pub failed: &'static str,
    pub alert: &'static str,
    pub enter: &'static str,
    pub arrows: &'static str,
    pub rule: &'static str,
    pub underline: &'static str,
    pub bullet: &'static str,
    pub sep: &'static str,
    pub ellipsis: &'static str,
    pub more: &'static str,
    border: border::Set<'static>,
}

impl Glyphs {
    pub(super) fn unicode(&self) -> bool {
        self.rule == "─"
    }

    pub(super) fn level(&self, percent: f32) -> char {
        let bars: &[char] = if self.rule == "─" {
            &['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█']
        } else {
            &['.', ':', '-', '=', '+', '*', '#', '@']
        };
        let step = (percent / 100.0 * bars.len() as f32).ceil() as usize;
        bars[step.clamp(1, bars.len()) - 1]
    }
}

const UNICODE: Glyphs = Glyphs {
    pointer: "❯",
    option: "○",
    online: "●",
    offline: "○",
    done: "✓",
    failed: "✗",
    alert: "▲",
    enter: "↩",
    arrows: "↑↓",
    rule: "─",
    underline: "━",
    bullet: "›",
    sep: "·",
    ellipsis: "…",
    more: "▾",
    border: border::ROUNDED,
};

const ASCII: Glyphs = Glyphs {
    pointer: ">",
    option: "o",
    online: "*",
    offline: "o",
    done: "+",
    failed: "x",
    alert: "!",
    enter: "",
    arrows: "up/down",
    rule: "-",
    underline: "=",
    bullet: "-",
    sep: "-",
    ellipsis: "...",
    more: "v",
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

#[derive(Clone, Copy, Debug)]
pub(super) struct Palette {
    coat: Color,
    shade: Color,
    light: Color,
    accent: Color,
}

/// Who keeps the user company: Ren, or the creature of the agent being talked to.
#[derive(Clone, Copy, Debug)]
pub(super) enum Figure {
    Ren(Pose),
    Agent {
        avatar: Avatar,
        mood: Mood,
        clock: Option<u64>,
        changed: Option<u64>,
        greeted: Option<u64>,
    },
}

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
    pub kinds: [Style; 3],
    pub border: Style,
    pub glyphs: &'static Glyphs,
    pub unicode: bool,
    home: Option<String>,
    /// Set when a draw includes the mascot, so only a visible cat keeps a timer.
    pub drew: Cell<bool>,
    pub seat: Cell<Option<Rect>>,
    pub targets: RefCell<Vec<(Rect, super::app::Click)>>,
    pub due: Cell<Option<u64>>,
    mono: bool,
    exact: bool,
    light: bool,
    pub cache: RefCell<markdown::Cache>,
    pub images: Option<RefCell<small::Images>>,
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
                kinds: [bold, plain, plain.add_modifier(Modifier::DIM)],
                glyphs,
                unicode,
                home,
                drew: Cell::new(false),
                seat: Cell::new(None),
                targets: RefCell::default(),
                due: Cell::new(None),
                mono: true,
                exact: false,
                light: false,
                cache: RefCell::default(),
                images: None,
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
        let hues: [u32; 3] = if name == ThemeName::Light {
            [0x002F_5C85, 0x006B_4A8C, 0x001F_6B60]
        } else {
            [0x009B_B8D3, 0x00C3_A8E0, 0x008F_D0C4]
        };
        let hue =
            |index: usize, named: Color| plain.fg(if exact { rgb(hues[index]) } else { named });
        Self {
            base,
            strong: base.add_modifier(Modifier::BOLD),
            accent: fg(2, Color::Green),
            muted: fg(3, Color::DarkGray),
            attention: fg(4, Color::Yellow),
            error: fg(5, Color::Red),
            surface: bg(6),
            selected: bg(7),
            kinds: [
                hue(0, Color::Blue),
                hue(1, Color::Magenta),
                hue(2, Color::Cyan),
            ],
            border: fg(8, Color::DarkGray),
            glyphs,
            unicode,
            home,
            drew: Cell::new(false),
            seat: Cell::new(None),
            targets: RefCell::default(),
            due: Cell::new(None),
            mono: false,
            exact,
            light: name == ThemeName::Light,
            cache: RefCell::default(),
            images: (exact && unicode && small::supported(&env)).then(RefCell::default),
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

    pub(super) fn target(&self, area: Rect, click: super::app::Click) {
        if area.width > 0 && area.height > 0 {
            self.targets.borrow_mut().push((area, click));
        }
    }

    pub(super) fn cover(&self, area: Rect) {
        self.targets
            .borrow_mut()
            .retain(|(rect, _)| !rect.intersects(area));
    }

    pub(super) fn click_at(&self, column: u16, row: u16) -> Option<super::app::Click> {
        let at = (column, row).into();
        let targets = self.targets.borrow();
        targets
            .iter()
            .rev()
            .find(|(rect, _)| rect.contains(at))
            .map(|(_, click)| click.clone())
    }

    pub(super) fn next_frame(&self) {
        self.targets.borrow_mut().clear();
        self.drew.set(false);
        self.seat.set(None);
        self.due.set(None);
        self.cache.borrow_mut().next_frame();
    }

    fn palette(&self, avatar: Avatar) -> Palette {
        let creature = creatures::ALL[usize::from(avatar.creature) % creatures::ALL.len()];
        let rgb = |value: u32| {
            let [_, r, g, b] = value.to_be_bytes();
            // Pastels are deepened to stay readable on a light screen.
            let deep = |c: u8| if self.light { c / 4 * 3 } else { c };
            Color::Rgb(deep(r), deep(g), deep(b))
        };
        if avatar.colour == Avatar::REN {
            return self.ren();
        }
        if !self.exact {
            return Palette {
                coat: creature.named,
                shade: creature.named,
                light: Color::White,
                accent: Color::Yellow,
            };
        }
        let [coat, shade, light] =
            creature.colours[usize::from(avatar.colour) % creature.colours.len()];
        Palette {
            coat: rgb(coat),
            shade: rgb(shade),
            light: rgb(light),
            accent: rgb(creature.accent),
        }
    }

    // Ren's lime, shared with `main`.
    fn ren(&self) -> Palette {
        let coat = self.accent.fg.unwrap_or(Color::Reset);
        let (shade, light) = match (self.exact, self.light) {
            (true, false) => (Color::Rgb(0x86, 0xB3, 0x5C), Color::Rgb(0xF0, 0xFB, 0xDF)),
            (true, true) => (coat, Color::Rgb(0xA8, 0xC8, 0x80)),
            (false, _) => (coat, Color::White),
        };
        Palette {
            coat,
            shade,
            light,
            accent: coat,
        }
    }

    fn soon(&self, due: Option<u64>) {
        self.due
            .set([self.due.get(), due].into_iter().flatten().min());
    }

    // Without colour everything drawn is solid except eyes and noses, which stay holes.
    fn tint(&self, ink: Ink, palette: Palette) -> Option<Color> {
        let pick = |rgb: (u8, u8, u8), named: Color| {
            if self.exact {
                Color::Rgb(rgb.0, rgb.1, rgb.2)
            } else {
                named
            }
        };
        if self.mono {
            return (!matches!(ink, Ink::Empty | Ink::Dark | Ink::White)).then_some(Color::Reset);
        }
        Some(match ink {
            Ink::Empty => return None,
            Ink::Coat => palette.coat,
            Ink::Shade => palette.shade,
            Ink::Light => palette.light,
            Ink::Accent => palette.accent,
            Ink::Pink => pick((0xF0, 0x8C, 0xA5), Color::LightRed),
            Ink::Dark => pick((0x23, 0x20, 0x2C), Color::Black),
            Ink::White => pick((0xFF, 0xFF, 0xFF), Color::White),
            Ink::Tear => pick((0x7F, 0xB8, 0xF5), Color::LightBlue),
        })
    }

    pub(super) fn paint(&self, grid: &Grid, palette: Palette) -> Vec<Line<'static>> {
        grid.chunks(2)
            .map(|pair| {
                let spans = (0..pair[0].len())
                    .map(|x| {
                        let top = self.tint(pair[0][x], palette);
                        let bottom = pair.get(1).and_then(|row| self.tint(row[x], palette));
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

    fn face_colour(&self, avatar: Avatar) -> Color {
        match self.mono {
            true => Color::Reset,
            false => self.palette(avatar).coat,
        }
    }

    pub(super) fn face(&self, avatar: Avatar, mood: Mood, clock: Option<u64>) -> Span<'static> {
        let (text, due) = avatar::face(avatar, mood, clock, self.unicode);
        self.soon(due);
        Span::styled(text, Style::new().fg(self.face_colour(avatar)))
    }

    // The creature in its fixed canvas, with the state mark beside the second row.
    pub(super) fn portrait(
        &self,
        avatar: Avatar,
        mood: Mood,
        clock: Option<u64>,
        changed: Option<u64>,
        greeted: Option<u64>,
    ) -> Vec<Line<'static>> {
        if !self.unicode {
            let width = avatar::WIDTH;
            let blank = || Line::raw(" ".repeat(width + 2));
            let face = self.face(avatar, mood, clock);
            let pad = Span::raw(" ".repeat(width + 2 - face.width()));
            let mut lines = vec![Line::from(vec![face, pad])];
            lines.resize_with(self.creature_rows(), blank);
            return lines;
        }
        let portrait = avatar::portrait(avatar, mood, clock, changed, greeted);
        self.soon(portrait.due);
        let mut lines = self.paint(&portrait.grid, self.palette(avatar));
        for (number, line) in lines.iter_mut().enumerate() {
            let mark = if number == 1 { portrait.mark } else { ' ' };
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
        let mut lines = self.paint(&pet::pixels(pose), self.ren());
        self.mark(&mut lines, pose);
        lines
    }

    // Hearts, question marks and the like, written over the cells of the picture.
    fn mark(&self, lines: &mut [Line<'static>], pose: Pose) {
        for (row, column, text) in pet::marks(pose) {
            let style = match text {
                "♥" => Style::new().fg(self.tint(Ink::Pink, self.ren()).unwrap_or(Color::Reset)),
                _ => self.accent,
            };
            let Some(line) = lines.get_mut(row * 2) else {
                continue;
            };
            let at = column.min(line.spans.len().saturating_sub(1));
            for (offset, c) in text.chars().enumerate() {
                if let Some(span) = line.spans.get_mut(at + offset) {
                    *span = Span::styled(c.to_string(), style.add_modifier(Modifier::BOLD));
                }
            }
        }
    }

    pub(super) const fn creature_rows(&self) -> usize {
        if self.unicode { avatar::ROWS } else { 5 }
    }

    pub(super) fn small_rows(&self) -> usize {
        match self.images {
            Some(_) => avatar::ROWS.div_ceil(2),
            None => self.creature_rows(),
        }
    }

    // The same pixels at half the size, for terminals that can show images.
    pub(super) fn small(&self, figure: Figure) -> Vec<Line<'static>> {
        let Some(images) = &self.images else {
            return self.figure(figure);
        };
        let (grid, palette, mark) = match figure {
            Figure::Ren(pose) => {
                self.drew.set(true);
                let hearts = (pose.hearts > 0).then_some("♥");
                let mark = pose.mark.or(hearts).unwrap_or_default().to_owned();
                (pet::pixels(pose), self.ren(), mark)
            }
            Figure::Agent {
                avatar,
                mood,
                clock,
                changed,
                greeted,
            } => {
                let shown = avatar::portrait(avatar, mood, clock, changed, greeted);
                self.soon(shown.due);
                (shown.grid, self.palette(avatar), shown.mark.to_string())
            }
        };
        let cells = images
            .borrow_mut()
            .show(&grid, |ink| self.tint(ink, palette));
        cells
            .into_iter()
            .enumerate()
            .map(|(number, mut spans)| {
                let mark = if number == 1 { mark.as_str() } else { "" };
                spans.push(Span::styled(format!(" {mark}"), self.muted));
                Line::from(spans)
            })
            .collect()
    }

    pub(super) fn figure(&self, figure: Figure) -> Vec<Line<'static>> {
        match figure {
            Figure::Ren(pose) => self.mascot(pose),
            Figure::Agent {
                avatar,
                mood,
                clock,
                changed,
                greeted,
            } => self.portrait(avatar, mood, clock, changed, greeted),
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

    /// A headline beside the creature, or alone when there is no room for it.
    pub(super) fn hero(
        &self,
        figure: Figure,
        title: &str,
        subtitle: &str,
        width: u16,
    ) -> Vec<Line<'static>> {
        let title = Line::styled(title.to_owned(), self.strong);
        let subtitle = Line::styled(subtitle.to_owned(), self.muted);
        if usize::from(width) < pet::WIDTH + 3 + title.width().max(subtitle.width()) {
            return vec![title, subtitle];
        }
        let mut lines = self.figure(figure);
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
