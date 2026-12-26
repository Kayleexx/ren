//! Markdown as terminal lines. The text is untrusted: it is only cleaned and laid out.

use super::{
    highlight::Highlighter,
    theme::{Theme, wrap},
};
use crate::output::clean;
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Options, Parser, Tag, TagEnd};
use ratatui::{
    style::{Modifier, Style},
    text::{Line, Span},
};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hash, Hasher},
    rc::Rc,
};
use unicode_segmentation::UnicodeSegmentation;

const CACHED_LINES: usize = 40_000;

pub(super) type Lines = Rc<Vec<Line<'static>>>;

#[derive(Debug)]
pub(super) struct Block {
    pub lines: Lines,
    pub len: usize,
}

#[derive(Debug, Default)]
pub(super) struct Cache {
    entries: HashMap<(u64, usize, bool), (Lines, u64)>,
    held: usize,
    frame: u64,
}

impl Cache {
    pub(super) fn next_frame(&mut self) {
        if self.held > CACHED_LINES {
            let frame = self.frame;
            self.entries.retain(|_, (_, used)| *used == frame);
            self.held = self.entries.values().map(|(lines, _)| lines.len()).sum();
        }
        self.frame += 1;
    }

    #[cfg(test)]
    pub(super) fn held(&self) -> usize {
        self.held
    }
}

// Cached per block, so a growing answer only lays out its last block again.
pub(super) fn render(theme: &Theme, text: &str, width: usize, raw: bool) -> Vec<Block> {
    let parts = if raw { vec![text] } else { split(text) };
    let mut blocks: Vec<Block> = parts
        .into_iter()
        .map(|part| {
            let mut hash = DefaultHasher::new();
            part.hash(&mut hash);
            let key = (hash.finish(), width, raw);
            let mut cache = theme.cache.borrow_mut();
            let frame = cache.frame;
            let lines = if let Some((lines, used)) = cache.entries.get_mut(&key) {
                *used = frame;
                Rc::clone(lines)
            } else {
                let lines = Rc::new(if raw {
                    wrap(&part.replace('\t', "    "), width)
                        .into_iter()
                        .map(Line::from)
                        .collect()
                } else {
                    layout(theme, part, width)
                });
                cache.held += lines.len();
                cache.entries.insert(key, (Rc::clone(&lines), frame));
                lines
            };
            let len = lines.len();
            Block { lines, len }
        })
        .collect();
    if let Some(last) = blocks.last_mut() {
        while last.len > 0 && last.lines[last.len - 1].width() == 0 {
            last.len -= 1;
        }
    }
    blocks
}

fn split(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut at, mut blank) = (0, 0, false);
    let mut fence: Option<(char, usize)> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if blank && fence.is_none() && !line.starts_with([' ', '\t']) && !trimmed.is_empty() {
            parts.push(&text[start..at]);
            start = at;
        }
        let mark = trimmed.chars().next().filter(|c| matches!(c, '`' | '~'));
        let run = mark.map_or(0, |m| trimmed.chars().take_while(|c| *c == m).count());
        match (fence, mark) {
            (None, Some(m)) if run >= 3 => fence = Some((m, run)),
            (Some((open, size)), Some(m))
                if m == open && run >= size && trimmed[run..].trim().is_empty() =>
            {
                fence = None;
            }
            _ => {}
        }
        blank = trimmed.is_empty();
        at += line.len();
    }
    parts.push(&text[start..]);
    parts
}

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

pub(super) fn code_blocks(text: &str) -> Vec<(String, String)> {
    let mut found = Vec::new();
    let mut open: Option<(String, String)> = None;
    for event in Parser::new_ext(text, options()) {
        match event {
            Event::Start(Tag::CodeBlock(kind)) => open = Some((language(&kind), String::new())),
            Event::Text(part) => {
                if let Some((_, code)) = &mut open {
                    code.push_str(&part);
                }
            }
            Event::End(TagEnd::CodeBlock) => found.extend(open.take()),
            _ => {}
        }
    }
    found
}

fn language(kind: &CodeBlockKind<'_>) -> String {
    match kind {
        CodeBlockKind::Fenced(info) => {
            let word = info.split([' ', ',', '{']).next().unwrap_or("");
            clean(word).chars().take(20).collect()
        }
        CodeBlockKind::Indented => String::new(),
    }
}

type Piece = (String, Style);

fn flow(pieces: &[Piece], width: usize) -> Vec<Vec<Span<'static>>> {
    let width = width.max(1);
    let mut lines: Vec<Vec<Span<'static>>> = vec![Vec::new()];
    let mut used = 0;
    let push = |lines: &mut Vec<Vec<Span<'static>>>, text: &str, style: Style| {
        let Some(line) = lines.last_mut() else {
            return;
        };
        match line.last_mut() {
            Some(last) if last.style == style => last.content.to_mut().push_str(text),
            _ => line.push(Span::styled(text.to_owned(), style)),
        }
    };
    for (text, style) in pieces {
        for (number, hard) in text.split('\n').enumerate() {
            if number > 0 {
                lines.push(Vec::new());
                used = 0;
            }
            for word in hard.split_inclusive(' ') {
                let size = Span::raw(word.trim_end()).width();
                if used > 0 && used + size > width {
                    lines.push(Vec::new());
                    used = 0;
                }
                // A space past the last column is not drawn.
                let word = if used + Span::raw(word).width() > width {
                    word.trim_end()
                } else {
                    word
                };
                if size <= width {
                    if used == 0 && lines.len() > 1 && word.trim().is_empty() {
                        continue;
                    }
                    push(&mut lines, word, *style);
                    used += Span::raw(word).width();
                    continue;
                }
                for grapheme in word.graphemes(true) {
                    let size = Span::raw(grapheme).width();
                    if used + size > width {
                        lines.push(Vec::new());
                        used = 0;
                    }
                    push(&mut lines, grapheme, *style);
                    used += size;
                }
            }
        }
    }
    lines
}

struct Layout<'a> {
    theme: &'a Theme,
    width: usize,
    lines: Vec<Line<'static>>,
    inline: Vec<Piece>,
    styles: Vec<Style>,
    quote: usize,
    lists: Vec<Option<u64>>,
    marker: Option<String>,
    link: Option<(String, usize)>,
    code: Option<(String, String)>,
    table: Vec<Vec<Vec<Piece>>>,
}

impl Layout<'_> {
    fn style(&self) -> Style {
        self.styles.last().copied().unwrap_or_default()
    }

    fn text(&mut self, text: &str, style: Style) {
        // Entities can spell control characters, so every piece is cleaned after parsing.
        self.inline.push((clean(text), style));
    }

    fn indent(&self) -> usize {
        self.quote * 2 + self.lists.len() * 2
    }

    fn emit(&mut self, spans: Vec<Span<'static>>) {
        let bar = if self.theme.unicode { "│ " } else { "| " };
        let mut line = Vec::new();
        if self.quote > 0 {
            line.push(Span::styled(bar.repeat(self.quote), self.theme.border));
        }
        let depth = self.lists.len();
        if let Some(marker) = self.marker.take() {
            let pad = " ".repeat(depth.saturating_sub(1) * 2);
            line.push(Span::styled(format!("{pad}{marker}"), self.theme.accent));
        } else if depth > 0 {
            line.push(Span::raw(" ".repeat(depth * 2)));
        }
        line.extend(spans);
        self.lines.push(Line::from(line));
    }

    fn flush(&mut self) {
        let inline = std::mem::take(&mut self.inline);
        if inline.is_empty() && self.marker.is_none() {
            return;
        }
        let marked = self.marker.as_ref().map_or(0, |m| m.chars().count());
        let indent = (self.indent() + marked).saturating_sub(if marked > 0 { 2 } else { 0 });
        for spans in flow(&inline, self.width.saturating_sub(indent)) {
            self.emit(spans);
        }
    }

    fn gap(&mut self) {
        if self.lists.is_empty() && self.lines.last().is_some_and(|l| l.width() > 0) {
            let bar = if self.theme.unicode { "│" } else { "|" };
            self.lines.push(if self.quote > 0 {
                Line::styled(bar, self.theme.border)
            } else {
                Line::default()
            });
        }
    }

    fn rule(&self, width: usize, heavy: bool) -> Line<'static> {
        let glyph = match (self.theme.unicode, heavy) {
            (true, true) => "━",
            (true, false) => "─",
            (false, true) => "=",
            (false, false) => "-",
        };
        Line::styled(glyph.repeat(width), self.theme.border)
    }

    fn start(&mut self, tag: Tag<'_>) {
        let base = self.style();
        match tag {
            Tag::Heading { level, .. } => {
                self.flush();
                let style = match level {
                    HeadingLevel::H1 | HeadingLevel::H2 => self.theme.accent,
                    _ => self.theme.strong,
                };
                self.styles.push(style.add_modifier(Modifier::BOLD));
            }
            Tag::Emphasis => self.styles.push(base.add_modifier(Modifier::ITALIC)),
            Tag::Strong => self.styles.push(base.add_modifier(Modifier::BOLD)),
            Tag::Strikethrough => self.styles.push(base.add_modifier(Modifier::CROSSED_OUT)),
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                self.link = Some((clean(&dest_url), self.inline.len()));
                self.styles.push(base.add_modifier(Modifier::UNDERLINED));
            }
            Tag::BlockQuote(_) => {
                self.flush();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush();
                self.code = Some((language(&kind), String::new()));
            }
            Tag::List(first) => {
                self.flush();
                self.lists.push(first);
            }
            Tag::Item => {
                let bullet = self.theme.glyphs.bullet;
                self.marker = Some(match self.lists.last_mut() {
                    Some(Some(number)) => {
                        let marker = format!("{number}. ");
                        *number = number.saturating_add(1);
                        marker
                    }
                    _ => format!("{bullet} "),
                });
            }
            Tag::Table(_) => {
                self.flush();
                self.table.clear();
            }
            Tag::TableHead | Tag::TableRow => self.table.push(Vec::new()),
            _ => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph => {
                self.flush();
                self.gap();
            }
            TagEnd::Heading(level) => {
                let width = flow(&self.inline, self.width)
                    .into_iter()
                    .map(|spans| spans.iter().map(Span::width).sum())
                    .max()
                    .unwrap_or(0);
                self.styles.pop();
                self.flush();
                match level {
                    HeadingLevel::H1 => self.lines.push(self.rule(width, true)),
                    HeadingLevel::H2 => self.lines.push(self.rule(width, false)),
                    _ => {}
                }
                self.gap();
            }
            TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                self.styles.pop();
            }
            TagEnd::Link | TagEnd::Image => {
                self.styles.pop();
                if let Some((url, from)) = self.link.take() {
                    let shown: String = self.inline.iter().skip(from).map(|p| &*p.0).collect();
                    // The destination is always visible: a label cannot disguise it.
                    if shown != url && format!("mailto:{shown}") != url {
                        self.text(&format!(" ({url})"), self.theme.muted);
                    }
                }
            }
            TagEnd::BlockQuote(_) => {
                self.flush();
                while self
                    .lines
                    .last()
                    .is_some_and(|l| l.to_string().trim() == "│")
                {
                    self.lines.pop();
                }
                self.quote = self.quote.saturating_sub(1);
                self.gap();
            }
            TagEnd::CodeBlock => {
                if let Some((language, code)) = self.code.take() {
                    self.code_block(&language, &code);
                    self.gap();
                }
            }
            TagEnd::Item => self.flush(),
            TagEnd::List(_) => {
                self.lists.pop();
                self.gap();
            }
            TagEnd::TableCell => {
                let cell = std::mem::take(&mut self.inline);
                if let Some(row) = self.table.last_mut() {
                    row.push(cell);
                }
            }
            TagEnd::Table => {
                self.table();
                self.gap();
            }
            _ => {}
        }
    }

    fn code_block(&mut self, language: &str, code: &str) {
        let theme = self.theme;
        let indent = self.indent();
        let width = self.width.saturating_sub(indent).max(4);
        let label = if language.is_empty() {
            "code"
        } else {
            language
        };
        let glyph = if theme.unicode { "─" } else { "-" };
        let head = format!("{glyph}{glyph} {label} ");
        let fill = glyph.repeat(width.saturating_sub(Span::raw(head.as_str()).width()));
        self.emit(vec![Span::styled(format!("{head}{fill}"), theme.border)]);
        let mut highlighter = Highlighter::new(language);
        let wrapped = if theme.unicode { "↪ " } else { "> " };
        for line in code.trim_end_matches('\n').split('\n') {
            let line = clean(&line.replace('\t', "    "));
            let mut rows: Vec<Vec<Span<'static>>> = vec![Vec::new()];
            let mut used = 0;
            for (text, style) in highlighter.line(theme, &line) {
                for grapheme in text.graphemes(true) {
                    let size = Span::raw(grapheme).width();
                    if used + size > width - 2 {
                        rows.push(Vec::new());
                        used = 0;
                    }
                    used += size;
                    let Some(row) = rows.last_mut() else {
                        continue;
                    };
                    match row.last_mut() {
                        Some(last) if last.style == style => {
                            last.content.to_mut().push_str(grapheme);
                        }
                        _ => row.push(Span::styled(grapheme.to_owned(), style)),
                    }
                }
            }
            for (number, row) in rows.into_iter().enumerate() {
                let lead = if number == 0 { "  " } else { wrapped };
                let mut spans = vec![Span::styled(lead, theme.muted)];
                spans.extend(row);
                let used: usize = spans.iter().map(Span::width).sum();
                spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
                let spans = spans
                    .into_iter()
                    .map(|s| Span::styled(s.content, theme.surface.patch(s.style)))
                    .collect();
                self.emit(spans);
            }
        }
        self.emit(vec![Span::styled(glyph.repeat(width), theme.border)]);
    }

    fn table(&mut self) {
        let table = std::mem::take(&mut self.table);
        let columns = table.iter().map(Vec::len).max().unwrap_or(0);
        if columns == 0 {
            return;
        }
        let width = self.width.saturating_sub(self.indent());
        let size =
            |cell: &[Piece]| -> usize { cell.iter().map(|p| Span::raw(&*p.0).width()).sum() };
        let mut widths: Vec<usize> = (0..columns)
            .map(|c| {
                table
                    .iter()
                    .filter_map(|row| row.get(c))
                    .map(|cell| size(cell))
                    .max()
                    .unwrap_or(0)
                    .max(1)
            })
            .collect();
        let room = width.saturating_sub(3 * (columns - 1));
        if room < columns * 6 {
            return self.records(&table);
        }
        while widths.iter().sum::<usize>() > room {
            let Some(widest) = widths.iter_mut().max() else {
                break;
            };
            *widest -= 1;
        }
        let (bar, line, cross) = if self.theme.unicode {
            (" │ ", "─", "─┼─")
        } else {
            (" | ", "-", "-+-")
        };
        for (number, row) in table.iter().enumerate() {
            let cells: Vec<Vec<Vec<Span<'static>>>> = widths
                .iter()
                .enumerate()
                .map(|(c, width)| {
                    let mut cell = row.get(c).cloned().unwrap_or_default();
                    if number == 0 {
                        for piece in &mut cell {
                            piece.1 = piece.1.add_modifier(Modifier::BOLD);
                        }
                    }
                    flow(&cell, *width)
                })
                .collect();
            let height = cells.iter().map(Vec::len).max().unwrap_or(1);
            for y in 0..height {
                let mut spans = Vec::new();
                for (c, width) in widths.iter().enumerate() {
                    if c > 0 {
                        spans.push(Span::styled(bar, self.theme.border));
                    }
                    let part = cells[c].get(y).cloned().unwrap_or_default();
                    let used: usize = part.iter().map(Span::width).sum();
                    spans.extend(part);
                    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
                }
                self.emit(spans);
            }
            if number == 0 {
                let rule = widths
                    .iter()
                    .map(|w| line.repeat(*w))
                    .collect::<Vec<_>>()
                    .join(cross);
                self.emit(vec![Span::styled(rule, self.theme.border)]);
            }
        }
    }

    fn records(&mut self, table: &[Vec<Vec<Piece>>]) {
        let Some((head, rows)) = table.split_first() else {
            return;
        };
        let width = self.width.saturating_sub(self.indent());
        for row in rows {
            for (column, cell) in row.iter().enumerate() {
                let mut pieces = head.get(column).cloned().unwrap_or_default();
                for piece in &mut pieces {
                    piece.1 = self.theme.muted;
                }
                pieces.push((": ".to_owned(), self.theme.muted));
                pieces.extend(cell.iter().cloned());
                for spans in flow(&pieces, width) {
                    self.emit(spans);
                }
            }
            self.emit(vec![Span::styled("·", self.theme.border)]);
        }
    }
}

fn layout(theme: &Theme, text: &str, width: usize) -> Vec<Line<'static>> {
    let mut out = Layout {
        theme,
        width: width.max(8),
        lines: Vec::new(),
        inline: Vec::new(),
        styles: Vec::new(),
        quote: 0,
        lists: Vec::new(),
        marker: None,
        link: None,
        code: None,
        table: Vec::new(),
    };
    for (event, at) in Parser::new_ext(text, options()).into_offset_iter() {
        let named = text.get(at).is_some_and(|source| source.starts_with("__"));
        match event {
            Event::Start(Tag::Strong) | Event::End(TagEnd::Strong) if named => {
                out.text("__", out.style());
            }
            Event::Start(tag) => out.start(tag),
            Event::End(tag) => out.end(tag),
            Event::Text(part) => {
                if let Some((_, code)) = &mut out.code {
                    code.push_str(&part);
                } else {
                    out.text(&part, out.style());
                }
            }
            Event::Code(part) => {
                let style = out.style().patch(theme.surface).patch(theme.attention);
                out.text(&part, style);
            }
            Event::Html(part) | Event::InlineHtml(part) => {
                out.text(part.trim_end_matches('\n'), theme.muted);
            }
            Event::SoftBreak => out.text(" ", out.style()),
            Event::HardBreak => out.text("\n", out.style()),
            Event::Rule => {
                out.flush();
                let rule = out.rule(out.width.saturating_sub(out.indent()), false);
                out.emit(rule.spans);
                out.gap();
            }
            Event::TaskListMarker(done) => {
                out.text(if done { "[x] " } else { "[ ] " }, theme.accent);
            }
            Event::InlineMath(part) | Event::DisplayMath(part) => out.text(&part, out.style()),
            Event::FootnoteReference(name) => out.text(&format!("[{name}]"), theme.muted),
        }
    }
    out.flush();
    if out.lines.last().is_some_and(|l| l.width() > 0) {
        out.lines.push(Line::default());
    }
    out.lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::prefs::ThemeName;

    fn theme() -> Theme {
        Theme::detect(ThemeName::Midnight, false, |name| {
            (name == "LANG").then(|| "C.UTF-8".to_owned())
        })
    }

    fn shown(theme: &Theme, text: &str, width: usize) -> Vec<String> {
        render(theme, text, width, false)
            .iter()
            .flat_map(|b| &b.lines[..b.len])
            .map(|line| line.to_string().trim_end().to_owned())
            .collect()
    }

    const DOCUMENT: &str = "# Title\n\nSome **bold**, *slanted* and `code`, a \
[link](https://example.com).\n\n- one\n  - nested\n- [x] done\n\n3. third\n4. fourth\n\n\
> quoted\n> words\n\n---\n\n| name | size |\n|------|------|\n| ren | small |\n\n\
```rust\nfn main() { // **not bold**\n    let s = \"# not a heading\";\n}\n```\n";

    #[test]
    fn structure_replaces_markers_and_code_stays_literal() {
        let lines = shown(&theme(), DOCUMENT, 60);
        let text = lines.join("\n");
        assert!(
            shown(&theme(), "see __init__.py and **this**", 60)
                .join("\n")
                .contains("see __init__.py and this")
        );
        for expected in [
            "Title\n━━━━━",
            "Some bold, slanted and code, a link (https://example.com).",
            "› one\n  › nested\n› [x] done",
            "3. third\n4. fourth",
            "│ quoted words",
            "name │ size",
            "ren  │ small",
            "── rust ",
            "fn main() { // **not bold**",
            "let s = \"# not a heading\";",
        ] {
            assert!(text.contains(expected), "{expected:?} in\n{text}");
        }
        let raw: Vec<String> = render(&theme(), DOCUMENT, 60, true)
            .iter()
            .flat_map(|b| &b.lines[..b.len])
            .map(ToString::to_string)
            .collect();
        assert!(raw.join("\n").starts_with("# Title\n\nSome **bold**"));
        let code = code_blocks(DOCUMENT);
        assert_eq!(code.len(), 1);
        assert_eq!(code[0].0, "rust");
        assert_eq!(
            code[0].1,
            "fn main() { // **not bold**\n    let s = \"# not a heading\";\n}\n"
        );
    }

    #[test]
    fn every_prefix_of_a_stream_and_every_width_fits() {
        let theme = theme();
        let text = format!(
            "{DOCUMENT}\n👩‍👩‍👧 émoji 漢字漢字漢字 {}\n\n| a | b | c | d | e |\n|-|-|-|-|-|\n\
             | {} | 2 | 3 | 4 | 5 |\n",
            "x".repeat(90),
            "long ".repeat(20)
        );
        let ends = text.char_indices().map(|(at, _)| at).chain([text.len()]);
        for end in ends {
            for line in render(&theme, &text[..end], 30, false) {
                for line in &line.lines[..line.len] {
                    assert!(line.width() <= 30, "{end}: {line}");
                }
            }
        }
        for width in [8, 12, 20, 200] {
            for block in render(&theme, &text, width, false) {
                assert!(block.lines.iter().all(|l| l.width() <= width), "{width}");
            }
        }
    }

    #[test]
    fn hostile_text_reaches_the_screen_as_text() {
        let hostile = "\u{1b}]52;c;AAAA\u{7}&#x1b;[31mred &#x9b;2J [safe](javascript:alert(1)) \
<script>x</script> \u{202e}evil\n\n```\n\u{1b}[2J$(rm -rf /)\n```";
        let text = shown(&theme(), hostile, 80).join("\n");
        assert!(
            !text.chars().any(|c| c != '\n' && c.is_control()),
            "{text:?}"
        );
        assert!(!text.contains('\u{202e}'));
        assert!(text.contains("safe (javascript:alert(1))"), "{text}");
        assert!(text.contains("<script>x</script>") && text.contains("$(rm -rf /)"));
    }

    #[test]
    fn a_growing_answer_reuses_finished_blocks_and_the_cache_stays_bounded() {
        let theme = theme();
        let done = "first paragraph\n\n```sh\necho a\n\necho b\n```\n\n";
        let before = render(&theme, &format!("{done}tail"), 40, false);
        let after = render(&theme, &format!("{done}tail grows"), 40, false);
        assert_eq!(
            before.len(),
            3,
            "a blank line inside a fence must not split it"
        );
        assert!(Rc::ptr_eq(&before[0].lines, &after[0].lines));
        assert!(Rc::ptr_eq(&before[1].lines, &after[1].lines));
        assert!(!Rc::ptr_eq(&before[2].lines, &after[2].lines));

        for n in 0..3_000 {
            theme.cache.borrow_mut().next_frame();
            render(
                &theme,
                &format!("{n}\n{}", "- item\n".repeat(40)),
                40,
                false,
            );
        }
        let held = theme.cache.borrow().held();
        assert!(held <= CACHED_LINES + 200, "{held}");
    }
}
