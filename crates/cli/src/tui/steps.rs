use super::{
    app::App,
    tasks::described,
    theme::{Theme, fit},
};
use crossterm::event::KeyCode;
use ratatui::{
    style::Style,
    text::{Line, Span},
};
use std::{cell::Cell, collections::BTreeSet};

#[derive(Debug, Default)]
pub(super) struct Steps {
    pub focus: Option<usize>,
    open: BTreeSet<usize>,
    pub groups: Cell<usize>,
}

impl Steps {
    pub(super) fn reset(&mut self) {
        self.focus = None;
        self.open.clear();
        self.groups.set(0);
    }

    pub(super) fn toggle_mode(&mut self) {
        self.focus = match self.focus {
            Some(_) => None,
            None => self.groups.get().checked_sub(1),
        };
    }

    pub(super) fn is_open(&self, group: usize) -> bool {
        self.open.contains(&group)
    }

    pub(super) fn handle(&mut self, code: KeyCode, control: bool) -> bool {
        let Some(at) = self.focus else {
            return false;
        };
        let last = self.groups.get().saturating_sub(1);
        match code {
            KeyCode::Up => self.focus = Some(at.saturating_sub(1)),
            KeyCode::Down => self.focus = Some((at + 1).min(last)),
            KeyCode::Enter | KeyCode::Char(' ') if !self.open.remove(&at) => {
                self.open.insert(at);
            }
            KeyCode::Enter | KeyCode::Char(' ') => {}
            KeyCode::Right => {
                self.open.insert(at);
            }
            KeyCode::Left => {
                self.open.remove(&at);
            }
            KeyCode::Char('a') if !control => {
                if self.open.len() > last {
                    self.open.clear();
                } else {
                    self.open.extend(0..=last);
                }
            }
            KeyCode::Esc => self.focus = None,
            _ => {
                self.focus = None;
                return false;
            }
        }
        true
    }
}

#[derive(Default)]
pub(super) struct Walk {
    pub ordinal: usize,
    pub focus_line: Option<(usize, usize)>,
}

pub(super) struct Group {
    pub head: String,
    pub calls: Vec<(String, Vec<String>)>,
}

fn verb(label: &str) -> &str {
    label.split(' ').next().unwrap_or(label)
}

fn inputs(label: &str) -> Vec<String> {
    let Some((tool, arguments)) = label.split_once(' ') else {
        return Vec::new();
    };
    let Ok(fields) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(arguments)
    else {
        return vec![arguments.to_owned()];
    };
    fields
        .iter()
        .filter(|(name, _)| !(tool == "delegate" && *name == "agent"))
        .map(|(name, value)| match value.as_str() {
            Some(text) => format!("{name}: {text}"),
            None => format!("{name}: {value}"),
        })
        .collect()
}

pub(super) fn groups(tools: &[String]) -> Vec<Group> {
    let mut out = Vec::new();
    let mut rest = tools;
    while let Some(first) = rest.first() {
        let same = rest.iter().take_while(|t| verb(t) == verb(first)).count();
        let calls: Vec<(String, Vec<String>)> = rest[..same]
            .iter()
            .map(|t| (described(t), inputs(t)))
            .collect();
        let head = match (verb(first), same) {
            (_, 1) => calls[0].0.clone(),
            ("read_file", n) => format!("{n} files read"),
            ("list_files", n) => format!("{n} folders listed"),
            ("search_files", n) => format!("{n} file searches"),
            ("recall_memory", n) => format!("{n} memory searches"),
            ("delegate", n) => format!("{n} delegated tasks"),
            ("web_search", n) => format!("{n} web searches"),
            ("edit_file", n) => format!("{n} file edits"),
            ("create_file", n) => format!("{n} files created"),
            ("web_fetch", n) => format!("{n} web pages read"),
            (_, n) => format!("{n} {} calls", verb(first)),
        };
        out.push(Group { head, calls });
        rest = &rest[same..];
    }
    out
}

pub(super) fn lines(
    app: &App,
    theme: &Theme,
    turn: &protocol::MessageView,
    width: usize,
    walk: &mut Walk,
    base: usize,
    out: &mut Vec<Line<'static>>,
) {
    let g = theme.glyphs;
    let (closed, opened) = if theme.unicode {
        ("▸", "▾")
    } else {
        (">", "v")
    };
    let failed = &turn.failed;
    let pending = |n: usize| turn.unfinished.contains(&n);
    let mut at = 0;
    for group in groups(&turn.tools) {
        let first = at;
        at += group.calls.len();
        let lost = failed
            .iter()
            .filter(|call| (first..at).contains(&call.at))
            .count();
        let (mark, note) = match lost {
            0 if (first..at).any(pending) => (g.ellipsis, String::new()),
            0 => (g.done, String::new()),
            _ if group.calls.len() == 1 => (g.failed, String::new()),
            _ => (g.failed, format!(" {} {lost} failed", g.sep)),
        };
        let number = walk.ordinal;
        walk.ordinal += 1;
        let focused = app.steps.focus == Some(number);
        let open = app.steps.is_open(number);
        let style = if focused {
            theme.accent.patch(theme.selected)
        } else {
            theme.muted
        };
        if focused {
            walk.focus_line = Some((
                base + out.len(),
                1 + if open { group.calls.len() } else { 0 },
            ));
        }
        let fold = if open { opened } else { closed };
        let lead = if focused { g.pointer } else { " " };
        let hint = if focused {
            "  enter opens, up/down moves, esc leaves"
        } else {
            ""
        };
        let text = format!(" {lead} {fold} {mark} {}{note}{hint}", group.head);
        let text = fit(&text, width, g.ellipsis);
        let pad = if focused {
            width.saturating_sub(text.chars().count())
        } else {
            0
        };
        out.push(Line::from(vec![
            Span::styled(text, style),
            Span::styled(" ".repeat(pad), theme.selected),
        ]));
        if !open {
            continue;
        }
        for (offset, (call, args)) in group.calls.iter().enumerate() {
            let mark = if failed.iter().any(|call| call.at == first + offset) {
                g.failed
            } else if pending(first + offset) {
                g.ellipsis
            } else {
                " "
            };
            out.push(Line::styled(
                fit(&format!("    {mark} {call}"), width, g.ellipsis),
                Style::new(),
            ));
            for arg in args {
                out.push(Line::styled(
                    fit(&format!("        {arg}"), width, g.ellipsis),
                    theme.muted,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tools() -> Vec<String> {
        [
            r#"read_file {"path":"a.txt"}"#,
            r#"read_file {"path":"b.txt"}"#,
            r#"delegate {"agent":"sora","task":"document storage"}"#,
            r#"delegate {"agent":"mori","task":"document auth"}"#,
            r#"calculate {"expression":"1+1"}"#,
        ]
        .map(str::to_owned)
        .to_vec()
    }

    #[test]
    fn neighbouring_calls_of_one_kind_fold_into_one_group_with_their_inputs() {
        let found = groups(&tools());
        let heads: Vec<_> = found.iter().map(|g| g.head.as_str()).collect();
        assert_eq!(
            heads,
            ["2 files read", "2 delegated tasks", "calculated 1+1"]
        );
        assert_eq!(found[1].calls[0].1, ["task: document storage"]);
        assert_eq!(found[0].calls[1].1, ["path: b.txt"]);
    }

    #[test]
    fn each_group_opens_alone_and_other_keys_leave_step_mode() {
        let mut steps = Steps::default();
        steps.groups.set(3);
        steps.toggle_mode();
        assert_eq!(steps.focus, Some(2));
        assert!(steps.handle(KeyCode::Up, false) && steps.focus == Some(1));
        assert!(steps.handle(KeyCode::Enter, false) && steps.is_open(1) && !steps.is_open(2));
        assert!(steps.handle(KeyCode::Enter, false) && !steps.is_open(1));
        assert!(steps.handle(KeyCode::Char('a'), false));
        assert!((0..3).all(|n| steps.is_open(n)));
        assert!(steps.handle(KeyCode::Down, false) && steps.focus == Some(2));
        assert!(!steps.handle(KeyCode::Char('x'), false) && steps.focus.is_none());
        assert!(!steps.handle(KeyCode::Down, false));
    }
}
