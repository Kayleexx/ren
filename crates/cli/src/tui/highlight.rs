//! Just enough highlighting to read code: comments, strings, numbers and keywords.

use super::theme::Theme;
use ratatui::style::{Modifier, Style};

struct Language {
    names: &'static [&'static str],
    line_comment: &'static str,
    block_comments: bool,
    quotes: &'static [char],
    keywords: &'static str,
}

const LANGUAGES: [Language; 8] = [
    Language {
        names: &["rust", "rs"],
        line_comment: "//",
        block_comments: true,
        quotes: &['"'],
        keywords: "as async await break const continue crate dyn else enum extern false fn for if \
                   impl in let loop match mod move mut pub ref return self Self static struct super \
                   trait true type unsafe use where while",
    },
    Language {
        names: &["python", "py"],
        line_comment: "#",
        block_comments: false,
        quotes: &['"', '\''],
        keywords: "False None True and as assert async await break class continue def del elif else \
                   except finally for from global if import in is lambda not or pass raise return \
                   try while with yield",
    },
    Language {
        names: &["javascript", "js", "typescript", "ts", "jsx", "tsx"],
        line_comment: "//",
        block_comments: true,
        quotes: &['"', '\'', '`'],
        keywords: "async await break case catch class const continue default delete else export \
                   extends false finally for from function if import in instanceof interface let new \
                   null of return super switch this throw true try type typeof undefined var while \
                   yield",
    },
    Language {
        names: &["go"],
        line_comment: "//",
        block_comments: true,
        quotes: &['"', '\'', '`'],
        keywords: "break case chan const continue default defer else false for func go goto if \
                   import interface map nil package range return select struct switch true type var",
    },
    Language {
        names: &["c", "cpp", "c++", "java", "kotlin", "swift", "csharp", "cs"],
        line_comment: "//",
        block_comments: true,
        quotes: &['"', '\''],
        keywords: "auto bool break case catch char class const continue default do double else enum \
                   extern false final float for goto if import int long namespace new null nullptr \
                   private protected public return short signed sizeof static struct switch template \
                   this throw true try typedef union unsigned using val var virtual void while",
    },
    Language {
        names: &["sh", "bash", "shell", "zsh", "console"],
        line_comment: "#",
        block_comments: false,
        quotes: &['"', '\''],
        keywords: "case do done elif else esac export fi for function if in local return then until \
                   while",
    },
    Language {
        names: &[
            "toml",
            "yaml",
            "yml",
            "json",
            "ruby",
            "rb",
            "dockerfile",
            "makefile",
        ],
        line_comment: "#",
        block_comments: false,
        quotes: &['"', '\''],
        keywords: "true false null def end class module if else elsif do FROM RUN COPY",
    },
    Language {
        names: &["sql"],
        line_comment: "--",
        block_comments: true,
        quotes: &['\''],
        keywords: "select from where insert into values update set delete create table alter drop \
                   join left right inner on group by order having limit and or not null as primary \
                   key SELECT FROM WHERE INSERT INTO VALUES UPDATE SET DELETE CREATE TABLE ALTER \
                   DROP JOIN LEFT RIGHT INNER ON GROUP BY ORDER HAVING LIMIT AND OR NOT NULL AS \
                   PRIMARY KEY",
    },
];

pub(super) struct Highlighter {
    language: Option<&'static Language>,
    diff: bool,
    in_comment: bool,
}

impl Highlighter {
    pub(super) fn new(name: &str) -> Self {
        let name = name.to_ascii_lowercase();
        Self {
            language: LANGUAGES.iter().find(|l| l.names.contains(&name.as_str())),
            diff: name == "diff" || name == "patch",
            in_comment: false,
        }
    }

    pub(super) fn line(&mut self, theme: &Theme, line: &str) -> Vec<(String, Style)> {
        if self.diff {
            let style = match line.chars().next() {
                Some('+') => theme.accent,
                Some('-') => theme.error,
                Some('@') => theme.muted,
                _ => Style::new(),
            };
            return vec![(line.to_owned(), style)];
        }
        let Some(language) = self.language else {
            return vec![(line.to_owned(), Style::new())];
        };
        let comment = theme.muted.add_modifier(Modifier::ITALIC);
        let mut runs = Vec::new();
        let mut rest = line;
        while !rest.is_empty() {
            let (length, style) = if self.in_comment {
                let end = rest.find("*/");
                self.in_comment = end.is_none();
                (end.map_or(rest.len(), |at| at + 2), comment)
            } else if language.block_comments && rest.starts_with("/*") {
                self.in_comment = true;
                (2, comment)
            } else if rest.starts_with(language.line_comment) {
                (rest.len(), comment)
            } else {
                let first = rest.chars().next().unwrap_or(' ');
                if language.quotes.contains(&first) {
                    (string_end(rest, first), theme.attention)
                } else if first.is_alphanumeric() || first == '_' {
                    let end = rest
                        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                        .unwrap_or(rest.len());
                    let word = &rest[..end];
                    let style = if first.is_ascii_digit() {
                        theme.attention
                    } else if language.keywords.split_whitespace().any(|k| k == word) {
                        theme.accent
                    } else {
                        Style::new()
                    };
                    (end, style)
                } else {
                    (first.len_utf8(), Style::new())
                }
            };
            runs.push((rest[..length].to_owned(), style));
            rest = &rest[length..];
        }
        runs
    }
}

fn string_end(text: &str, quote: char) -> usize {
    let mut escaped = false;
    for (at, c) in text.char_indices().skip(1) {
        if c == quote && !escaped {
            return at + c.len_utf8();
        }
        escaped = c == '\\' && !escaped;
    }
    text.len()
}
