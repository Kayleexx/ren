//! What each agent may do. The daemon holds the rules; this only shows and requests them.

use super::theme::{Theme, ends, fit, window, wrap};
use crossterm::event::KeyCode;
use protocol::{AgentName, AgentView, Permission, PermissionView};
use ratatui::text::{Line, Span};

/// Least to most restrictive, as shown from left to right.
fn choices(tool: &str) -> &'static [Permission] {
    match tool {
        // Notes are read before any model call, so there is no moment to ask.
        "shared_memory" => &[Permission::Allow, Permission::Deny],
        folder if folder.starts_with("folder:") => &[Permission::Allow, Permission::Deny],
        _ => &[Permission::Allow, Permission::Ask, Permission::Deny],
    }
}

#[derive(Debug)]
pub(super) struct Permissions {
    pub agent: AgentName,
    /// Absent until the daemon answers.
    pub rules: Option<Vec<PermissionView>>,
    /// Row 0 chooses the agent; the rules follow.
    pub index: usize,
}

/// What a key asks of the daemon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Ask {
    Nothing,
    Show(AgentName),
    Change(String, Permission),
    Bypass,
}

impl Permissions {
    pub(super) fn new(agent: AgentName) -> Self {
        Self {
            agent,
            rules: None,
            index: 0,
        }
    }

    fn chosen(&self) -> Option<&PermissionView> {
        self.rules.as_ref()?.get(self.index.checked_sub(1)?)
    }

    fn may_bypass(&self, bypass: Option<bool>) -> bool {
        self.chosen().is_some_and(|rule| {
            rule.tool == EDITS
                && bypass.is_some()
                && (bypass == Some(true) || rule.permission != Permission::Deny)
        })
    }

    pub(super) fn shortcuts(&self, bypass: Option<bool>) -> Vec<(char, &'static str)> {
        let folder = self.chosen().is_some_and(|r| r.tool.starts_with("folder:"));
        let turn = if bypass == Some(true) {
            "turn bypass off"
        } else {
            "bypass: never ask"
        };
        let ask = folder.then_some(('a', "ask me about this folder"));
        let bypass = self.may_bypass(bypass).then_some(('b', turn));
        ask.into_iter().chain(bypass).collect()
    }

    /// Up and down choose a row, left and right change it. Enter and typing grant nothing.
    pub(super) fn key(&mut self, code: KeyCode, agents: &[AgentView], bypass: Option<bool>) -> Ask {
        let count = self.rules.as_ref().map_or(0, Vec::len);
        let step: isize = match code {
            KeyCode::Up => {
                self.index = self.index.saturating_sub(1);
                return Ask::Nothing;
            }
            KeyCode::Down => {
                self.index = (self.index + 1).min(count);
                return Ask::Nothing;
            }
            KeyCode::Char('a') => {
                return match self.chosen().filter(|r| r.tool.starts_with("folder:")) {
                    Some(rule) => Ask::Change(rule.tool.clone(), Permission::Ask),
                    None => Ask::Nothing,
                };
            }
            KeyCode::Char('b') => {
                return if self.may_bypass(bypass) {
                    Ask::Bypass
                } else {
                    Ask::Nothing
                };
            }
            KeyCode::Left => -1,
            KeyCode::Right => 1,
            _ => return Ask::Nothing,
        };
        if self.index == 0 {
            let current = agents.iter().position(|a| a.name == self.agent);
            let next = current.and_then(|at| agents.get(at.checked_add_signed(step)?));
            return match next {
                Some(agent) => {
                    self.agent = agent.name.clone();
                    self.rules = None;
                    Ask::Show(self.agent.clone())
                }
                None => Ask::Nothing,
            };
        }
        let Some(rule) = self.rules.as_ref().and_then(|r| r.get(self.index - 1)) else {
            return Ask::Nothing;
        };
        let choices = choices(&rule.tool);
        let current = choices.iter().position(|c| *c == rule.permission);
        match current.and_then(|at| choices.get(at.checked_add_signed(step)?)) {
            Some(choice) => Ask::Change(rule.tool.clone(), *choice),
            None => Ask::Nothing,
        }
    }
}

const EDITS: &str = "edit_files";

fn word(tool: &str, choice: Permission) -> &'static str {
    match choice {
        Permission::Allow if tool == EDITS => "without asking",
        Permission::Deny if tool == EDITS => "never",
        Permission::Allow => "yes",
        Permission::Ask => "ask me",
        Permission::Deny => "no",
    }
}

fn editing(permission: Permission, bypass: Option<bool>, chosen: bool) -> &'static str {
    match (permission, bypass, chosen) {
        (_, Some(true), true) => "BYPASS ON: writes without review. alt+b turns it off.",
        (_, Some(true), false) => "BYPASS ON: writes without review.",
        (Permission::Ask, Some(_), true) => {
            "Changes wait until you apply them. alt+b: bypass, never ask"
        }
        (Permission::Ask, ..) => "Changes wait until you apply them.",
        (Permission::Allow, Some(_), true) => {
            "Writes without review; deletes and risks wait. alt+b: bypass"
        }
        (Permission::Allow, ..) => "Writes without review; deletes and risks still wait.",
        (Permission::Deny, ..) => "Never changes files.",
    }
}

/// A tool's name and what allowing it means.
pub(super) fn explained(tool: &str) -> (&str, &'static str) {
    if let Some(folder) = tool.strip_prefix("folder:") {
        return (folder, "A folder outside this project that it may read.");
    }
    match tool {
        "list_files" => ("List folders", "See file names inside this project."),
        "read_file" => (
            "Read files",
            "Text files inside this project; never hidden or credential files.",
        ),
        "search_files" => ("Search files", "Find text inside this project's files."),
        EDITS | "edit_file" | "create_file" | "remove_file" => (
            "Edit files",
            "Create, change, move and delete project files.",
        ),
        "calculate" => ("Calculate", "Arithmetic only; touches no files."),
        "sha256" => ("Fingerprint text", "Works on text only; touches no files."),
        "delegate" => (
            "Ask other agents",
            "Hand part of a task to another agent here.",
        ),
        "web_search" => (
            "Search the web",
            "Asks again once a chat has seen web pages or secrets.",
        ),
        "web_fetch" => (
            "Read web pages",
            "Only pages you gave, search results and their own site.",
        ),
        "recall_memory" => ("Search its memory", "Look up notes this agent may see."),
        "remember" => (
            "Take notes",
            "Keep facts and methods, private to this agent.",
        ),
        "run_command" => (
            "Run commands",
            "In a locked box with no network. Changes wait for your review.",
        ),
        "install_packages" => (
            "Download packages",
            "Package registries only. Asks again after a chat's first one.",
        ),
        "shared_memory" => (
            "Read shared notes",
            "Project notes you marked shared. Rules apply either way.",
        ),
        other => (other, ""),
    }
}

pub(super) fn lines(
    page: &Permissions,
    theme: &Theme,
    width: u16,
    room: usize,
    bypass: Option<bool>,
    bypassed: bool,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mark = |row: usize| if row == page.index { g.pointer } else { " " };
    let style = |row: usize| {
        if row == page.index {
            theme.accent
        } else {
            theme.strong
        }
    };
    let mut lines = vec![ends(
        vec![Span::styled(format!("{} agent", mark(0)), style(0))],
        vec![Span::styled(format!("< @{} >", page.agent), theme.accent)],
        width,
    )];
    let Some(rules) = &page.rules else {
        lines.push(Line::styled("looking it up", theme.muted));
        return lines;
    };
    // Descriptions for every row when there is room, otherwise only for the chosen one.
    let roomy = room >= rules.len() * 2 + 7;
    let shown = if roomy {
        lines.push(theme.rule(width));
        rules.len()
    } else {
        room.saturating_sub(3).max(1)
    };
    for at in window(page.index.saturating_sub(1), rules.len(), shown) {
        let (rule, row) = (&rules[at], at + 1);
        let (name, about) = explained(&rule.tool);
        let choices = choices(&rule.tool)
            .iter()
            .map(|choice| {
                if *choice == rule.permission {
                    Span::styled(format!("[{}]", word(&rule.tool, *choice)), theme.accent)
                } else {
                    Span::styled(format!(" {} ", word(&rule.tool, *choice)), theme.muted)
                }
            })
            .collect();
        let name = fit(
            name,
            usize::from(width).saturating_sub(20).max(8),
            g.ellipsis,
        );
        lines.push(ends(
            vec![Span::styled(format!("{} {name}", mark(row)), style(row))],
            choices,
            width,
        ));
        if roomy || row == page.index {
            let about = match rule.tool == EDITS {
                true if bypassed && bypass.is_none() => {
                    "BYPASS ON in another window: writes without review. Turn it off there."
                }
                true => editing(rule.permission, bypass, row == page.index),
                false => about,
            };
            let about = match rule.tool.starts_with("folder:") && row == page.index {
                true => "A folder outside this project. Press a to be asked again.",
                false => about,
            };
            let about = fit(about, usize::from(width).saturating_sub(2), g.ellipsis);
            let style = if rule.tool == EDITS && (bypassed || bypass == Some(true)) {
                theme.error
            } else {
                theme.muted
            };
            lines.push(Line::styled(format!("  {about}"), style));
        }
    }
    if roomy {
        lines.push(theme.rule(width));
    }
    // A short screen keeps the rules in view and only the warning that matters.
    let notes = if roomy {
        format!(
            "For @{} here, running tasks included. No ends a running task that \
             already used the tool.\n\
             {} choose {} left/right change",
            page.agent, g.arrows, g.sep
        )
    } else {
        format!("left/right change {} deny ends tasks using it", g.sep)
    };
    lines.extend(
        wrap(&notes, usize::from(width))
            .into_iter()
            .map(|l| Line::styled(l, theme.muted)),
    );
    lines
}
