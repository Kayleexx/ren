use crate::storage::needle;
use std::{collections::BTreeMap, ops::Range};

struct Flat<'a> {
    raw: &'a str,
    text: String,
    at: Vec<usize>,
}

impl<'a> Flat<'a> {
    fn new(raw: &'a str) -> Self {
        let (mut text, mut at) = (String::with_capacity(raw.len()), Vec::new());
        let mut chars = raw
            .char_indices()
            .filter(|(_, c)| !c.is_whitespace())
            .peekable();
        while let Some((place, c)) = chars.next() {
            if c == ',' && chars.peek().is_some_and(|(_, next)| "})]".contains(*next)) {
                continue;
            }
            text.extend(c.to_lowercase());
            at.resize(text.len(), place);
        }
        Self { raw, text, at }
    }

    fn find(&self, quote: &str) -> impl Iterator<Item = Range<usize>> {
        self.text.match_indices(quote).filter_map(|(from, found)| {
            let start = *self.at.get(from)?;
            let last = *self.at.get(from + found.len().checked_sub(1)?)?;
            let end = last + self.raw[last..].chars().next()?.len_utf8();
            Some(start..end)
        })
    }
}

pub(crate) fn joined(left: &str, right: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let (mut before, mut after) = (left.chars().rev(), right.chars());
    let (Some(last), Some(first)) = (before.next(), after.next()) else {
        return false;
    };
    let digit = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit());
    match (last, first) {
        (last, first) if word(last) && word(first) => true,
        ('0'..='9', '.') => digit(after.next()),
        ('.', '0'..='9') => digit(before.next()),
        ('-', '0'..='9') => !before.next().is_some_and(word),
        _ => false,
    }
}

fn whole(raw: &str, found: &Range<usize>) -> bool {
    !joined(&raw[..found.start], &raw[found.start..])
        && !joined(&raw[..found.end], &raw[found.end..])
}

pub(crate) fn contains_whole(line: &str, text: &str) -> bool {
    line.match_indices(text)
        .any(|(at, _)| whole(line, &(at..at + text.len())))
}

pub(crate) fn widened<'a>(raw: &'a str, quote: &str) -> Option<&'a str> {
    let found = Flat::new(raw).find(quote).next()?;
    Some(&raw[widen(raw, found)])
}

fn widen(raw: &str, found: Range<usize>) -> Range<usize> {
    let Range { mut start, mut end } = found;
    while joined(&raw[..start], &raw[start..]) {
        start = raw.floor_char_boundary(start - 1);
    }
    while joined(&raw[..end], &raw[end..]) {
        end = raw.ceil_char_boundary(end + 1);
    }
    start..end
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Place {
    pub quote: String,
    pub lines: String,
}

pub(crate) type Places = BTreeMap<Place, usize>;

fn add(places: &mut Places, raw: &str, found: impl Iterator<Item = (String, Range<usize>)>) {
    let mut last = None;
    for (quote, found) in found {
        let from = raw[..found.start].rfind('\n').map_or(0, |at| at + 1);
        let to = raw[found.end..]
            .find('\n')
            .map_or(raw.len(), |at| found.end + at);
        let place = Place {
            quote,
            lines: needle(&raw[from..to]),
        };
        let here = Some((from, place.clone()));
        if last != here {
            last = here;
            *places.entry(place).or_default() += 1;
        }
    }
}

pub(crate) fn first(raw: &str, quotes: &[String]) -> Places {
    let flat = Flat::new(raw);
    let mut places = Places::new();
    for quote in quotes.iter().filter(|quote| !quote.is_empty()) {
        let found = flat.find(quote).map(|at| widen(raw, at));
        add(
            &mut places,
            raw,
            found.map(|at| (needle(&raw[at.clone()]), at)),
        );
        if !places.is_empty() {
            break;
        }
    }
    places
}

pub(crate) fn again(places: &mut Places, raw: &str, skip: usize, quotes: &[&str]) {
    let flat = Flat::new(raw);
    for quote in quotes {
        let found = flat.find(quote);
        let fresh = found.filter(|at| at.end > skip && whole(raw, at));
        add(places, raw, fresh.map(|at| ((*quote).to_owned(), at)));
    }
}

pub(crate) fn restyled(raw: &str, quote: &str) -> bool {
    let plain = |text: &str| -> String {
        text.lines()
            .map(|line| line.trim_start().trim_start_matches(['-', '*', '+', '>']))
            .collect::<Vec<_>>()
            .join("\n")
            .replace(['*', '`'], "")
    };
    let (raw, quote) = (plain(raw), needle(&plain(quote)));
    let found = Flat::new(&raw).find(&quote).any(|at| whole(&raw, &at));
    !quote.is_empty() && found
}
