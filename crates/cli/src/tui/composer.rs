use protocol::AgentName;
use std::ops::{Deref, Range};
use unicode_segmentation::UnicodeSegmentation;

const CUT: usize = 200;
const REMEMBERED: usize = 50;

#[derive(Debug, Default)]
pub(super) struct Composer {
    text: String,
    cursor: usize,
    anchor: Option<usize>,
    sent: Vec<String>,
    recalled: Option<(usize, String)>,
    pub helper: Option<AgentName>,
    pub command: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    LineStart,
    LineEnd,
    Up,
    Down,
}

impl Deref for Composer {
    type Target = str;

    fn deref(&self) -> &str {
        &self.text
    }
}

impl From<&str> for Composer {
    fn from(text: &str) -> Self {
        let mut composer = Self::default();
        composer.set(text.to_owned());
        composer
    }
}

impl PartialEq<&str> for Composer {
    fn eq(&self, other: &&str) -> bool {
        self.text == *other
    }
}

impl PartialEq<String> for Composer {
    fn eq(&self, other: &String) -> bool {
        self.text == *other
    }
}

impl Composer {
    pub(super) fn set(&mut self, text: String) {
        self.cursor = text.len();
        self.text = text;
        self.anchor = None;
        self.command = false;
    }

    pub(super) fn clear(&mut self) {
        self.set(String::new());
        self.recalled = None;
        self.helper = None;
    }

    pub(super) fn replace_before_cursor(&mut self, start: usize, text: &str) {
        self.anchor = None;
        self.text.replace_range(start..self.cursor, text);
        self.cursor = start + text.len();
    }

    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    pub(super) fn selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        let range = anchor.min(self.cursor)..anchor.max(self.cursor);
        (!range.is_empty()).then_some(range)
    }

    pub(super) fn selected(&self) -> Option<&str> {
        self.selection().map(|range| &self.text[range])
    }

    fn delete_selection(&mut self) -> bool {
        let range = self.selection();
        self.anchor = None;
        let Some(range) = range else {
            return false;
        };
        self.cursor = range.start;
        self.text.replace_range(range, "");
        true
    }

    pub(super) fn insert(&mut self, text: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    pub(super) fn erase(&mut self, movement: Move) {
        if self.delete_selection() {
            return;
        }
        self.anchor = Some(self.target(movement));
        self.delete_selection();
    }

    pub(super) fn go(&mut self, movement: Move, selecting: bool) {
        let target = self.target(movement);
        if selecting {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = target;
    }

    fn line_start(&self, at: usize) -> usize {
        self.text[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    fn line_end(&self, at: usize) -> usize {
        self.text[at..]
            .find('\n')
            .map_or(self.text.len(), |i| at + i)
    }

    fn target(&self, movement: Move) -> usize {
        let (before, after) = self.text.split_at(self.cursor);
        match movement {
            Move::Left => before
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(i, _)| i),
            Move::Right => after
                .graphemes(true)
                .next()
                .map_or(self.cursor, |g| self.cursor + g.len()),
            Move::WordLeft => before
                .unicode_word_indices()
                .next_back()
                .map_or(0, |(i, _)| i),
            Move::WordRight => after
                .unicode_word_indices()
                .next()
                .map_or(self.text.len(), |(i, w)| self.cursor + i + w.len()),
            Move::LineStart => self.line_start(self.cursor),
            Move::LineEnd => self.line_end(self.cursor),
            Move::Up | Move::Down => {
                let start = self.line_start(self.cursor);
                let column = self.text[start..self.cursor].graphemes(true).count();
                let line = match movement {
                    Move::Up if start == 0 => return 0,
                    Move::Up => self.line_start(start - 1),
                    _ => match self.line_end(self.cursor) {
                        end if end == self.text.len() => return end,
                        end => end + 1,
                    },
                };
                self.text[line..self.line_end(line)]
                    .grapheme_indices(true)
                    .nth(column)
                    .map_or_else(|| self.line_end(line), |(i, _)| line + i)
            }
        }
    }

    pub(super) fn remember(&mut self, sent: &str) {
        self.recalled = None;
        if self.sent.last().is_none_or(|last| last != sent) {
            self.sent.push(sent.to_owned());
        }
        if self.sent.len() > REMEMBERED {
            self.sent.remove(0);
        }
    }

    pub(super) fn forget(&mut self, sent: &str) {
        self.recalled = None;
        let cut = sent.chars().count() >= CUT;
        self.sent
            .retain(|kept| kept != sent && !(cut && kept.starts_with(sent)));
    }

    pub(super) fn recall(&mut self, older: bool) {
        let (at, draft) = match self.recalled.take() {
            Some(found) => found,
            None if older => (self.sent.len(), self.text.clone()),
            None => return,
        };
        let at = if older { at.saturating_sub(1) } else { at + 1 };
        match self.sent.get(at).cloned() {
            Some(text) => {
                self.set(text);
                self.recalled = Some((at, draft));
            }
            None => self.set(draft),
        }
    }

    pub(super) fn references(&self) -> String {
        self.text
            .split_whitespace()
            .filter(|word| word.starts_with('@') && word.contains(['.', '/', '#']))
            .collect::<Vec<_>>()
            .join(" ")
    }

    pub(super) fn rows(&self, width: usize) -> (Vec<Range<usize>>, usize, usize) {
        let width = width.max(1);
        let cells = |text: &str| ratatui::text::Span::raw(text).width();
        let mut rows = Vec::new();
        let (mut start, mut used, mut word) = (0, 0, None);
        for (at, grapheme) in self.text.grapheme_indices(true) {
            if grapheme == "\n" {
                rows.push(start..at);
                (start, used, word) = (at + 1, 0, None);
                continue;
            }
            if used + cells(grapheme) > width {
                let end = word.filter(|_| grapheme != " ").unwrap_or(at);
                rows.push(start..end);
                (start, used, word) = (end, cells(&self.text[end..at]), None);
            }
            used += cells(grapheme);
            if grapheme == " " {
                word = Some(at + 1);
            }
        }
        rows.push(start..self.text.len());
        let row = rows
            .iter()
            .rposition(|r| r.start <= self.cursor)
            .unwrap_or(0);
        let column = cells(&self.text[rows[row].start..self.cursor]);
        (rows, row, column)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_at_the_cursor_with_words_selection_and_history() {
        let mut composer = Composer::from("fix the naïve parser");
        composer.go(Move::WordLeft, false);
        composer.go(Move::WordLeft, false);
        composer.erase(Move::WordLeft);
        assert_eq!(composer, "fix naïve parser");
        composer.go(Move::WordRight, true);
        assert_eq!(composer.selected(), Some("naïve"));
        composer.insert("old");
        assert_eq!(composer, "fix old parser");
        composer.go(Move::LineEnd, false);
        composer.insert("\nsecond");
        composer.go(Move::Up, false);
        assert_eq!(composer.rows(80).1, 0);
        composer.erase(Move::LineStart);
        assert_eq!(composer, "d parser\nsecond");
        assert_eq!(composer.rows(4).0.len(), 5);

        composer.set("draft".to_owned());
        composer.remember("one");
        composer.remember("two");
        composer.recall(true);
        composer.recall(true);
        assert_eq!(composer, "one");
        composer.recall(false);
        composer.recall(false);
        assert_eq!(composer, "draft");
    }

    #[test]
    fn wraps_between_words_and_keeps_the_cursor_on_its_row() {
        let mut composer = Composer::from("alpha beta gamma");
        let (rows, row, column) = composer.rows(8);
        let text: Vec<&str> = rows.iter().map(|r| &composer[r.clone()]).collect();
        assert_eq!(text, ["alpha ", "beta ", "gamma"]);
        assert_eq!((row, column), (2, 5));
        composer.go(Move::WordLeft, false);
        composer.go(Move::WordLeft, false);
        assert_eq!((composer.rows(8).1, composer.rows(8).2), (1, 0));
    }
}
