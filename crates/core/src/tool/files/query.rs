use regex::bytes::{Regex, RegexBuilder};

const PATTERN_BYTES: usize = 1 << 20;

/// Rules out files that cannot contain the query before reading them line by line.
pub(super) fn skim(query: &str, fold: bool) -> Option<Regex> {
    if fold && !query.is_ascii() {
        return None;
    }
    RegexBuilder::new(&regex::escape(query))
        .unicode(!fold)
        .case_insensitive(fold)
        .build()
        .ok()
}

pub(super) fn patterned(query: &str) -> bool {
    query.contains([
        '.', '^', '$', '*', '+', '?', '(', ')', '[', ']', '{', '}', '|', '\\',
    ])
}

pub(super) fn respelled(query: &str, swap: impl Fn(char) -> Option<&'static str>) -> String {
    let mut spelled = String::new();
    let mut signs = query.chars();
    while let Some(sign) = signs.next() {
        if sign != '\\' {
            spelled.push(sign);
            continue;
        }
        let Some(escaped) = signs.next() else {
            spelled.push(sign);
            break;
        };
        match swap(escaped) {
            Some(other) => spelled.push_str(other),
            None => spelled.extend([sign, escaped]),
        }
    }
    spelled
}

pub(super) fn pattern(query: &str, fold: bool) -> Option<Regex> {
    let by_line = |escaped| match escaped {
        'A' => Some("^"),
        'z' => Some("$"),
        _ => None,
    };
    let mut either = format!("{}|(?:{})", regex::escape(query), respelled(query, by_line));
    let empty = |branch: &str| {
        let alone = RegexBuilder::new(branch).unicode(false).build();
        alone.is_ok_and(|regex| regex.is_match(b""))
    };
    if query.contains("\\|") && !query.split("\\|").any(empty) {
        let grep = respelled(query, |c| (c == '|').then_some("|").or_else(|| by_line(c)));
        either = format!("{either}|(?:{grep})");
    }
    let build = |unicode: bool| {
        RegexBuilder::new(&either)
            .unicode(unicode)
            .case_insensitive(fold)
            .multi_line(true)
            .crlf(true)
            .size_limit(PATTERN_BYTES)
            .build()
            .ok()
    };
    build(true).or_else(|| build(false))
}
