//! Pages that take over the workspace body, and menus that sit above the composer.

use super::{
    app::{App, Overlay, matching_actions, unfinished},
    attention,
    layout::{introduction, readable, split},
    theme::{Theme, fit, window, wrap},
};
use crate::output::line;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

const KEYS: [(&str, &str); 12] = [
    ("enter", "send or open"),
    ("alt+enter", "new line"),
    ("@", "pick an agent"),
    ("/  ctrl+k", "actions"),
    ("\\@  \\/", "send a literal @ or /"),
    ("tab", "next view"),
    ("pgup pgdn", "scroll"),
    ("ctrl+o", "show or fold tool steps"),
    ("ctrl+a", "answer what an agent is asking"),
    ("esc", "close"),
    ("ctrl+c", "cancel the shown task"),
    ("ctrl+d", "detach; work keeps running"),
];

/// Whether this is a short list that leaves the workspace visible behind it.
pub(super) fn is_menu(open: &Overlay) -> bool {
    matches!(open, Overlay::AgentPicker { .. } | Overlay::Palette { .. })
}

struct Rows<'a> {
    theme: &'a Theme,
    width: usize,
}

impl Rows<'_> {
    fn row(&self, selected: bool, text: &str) -> Line<'static> {
        let g = self.theme.glyphs;
        let text = fit(text, self.width.saturating_sub(2), g.ellipsis);
        let pad = " ".repeat(
            self.width
                .saturating_sub(2 + Span::raw(text.as_str()).width()),
        );
        let (mark, style) = if selected {
            (g.pointer, self.theme.accent.patch(self.theme.selected))
        } else {
            (" ", Style::new())
        };
        Line::styled(format!("{mark} {text}{pad}"), style)
    }

    fn prose(&self, text: &str, style: Style) -> Vec<Line<'static>> {
        wrap(text, self.width)
            .into_iter()
            .map(|line| Line::styled(line, style))
            .collect()
    }

    fn muted(&self, text: &str) -> Line<'static> {
        Line::styled(
            fit(text, self.width, self.theme.glyphs.ellipsis),
            self.theme.muted,
        )
    }
}

/// A menu along the bottom of `area`, only as tall as its entries.
pub(super) fn menu(app: &App, open: &Overlay, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let rows = Rows {
        theme,
        width: usize::from(area.width),
    };
    // The divider is the first thing to go when rows are scarce.
    let ruled = area.height >= 4;
    let room = usize::from(area.height)
        .saturating_sub(1 + usize::from(ruled))
        .max(1);
    let mut lines = Vec::new();
    if ruled {
        lines.push(theme.rule(area.width));
    }
    match open {
        Overlay::AgentPicker { filter, index } => {
            let matches = app.picker_matches(filter);
            lines.push(Line::styled(
                format!("switch agent  @{filter}"),
                theme.accent,
            ));
            if matches.is_empty() {
                lines.push(rows.muted("no agent matches"));
            }
            lines.extend(window(*index, matches.len(), room).map(|i| {
                let agent = matches[i];
                let text = format!("{:<14}{}", agent.name, agent.purpose);
                rows.row(i == *index, &text)
            }));
        }
        Overlay::Palette { input, index } => {
            let matches = matching_actions(input);
            lines.push(Line::styled(format!("actions  /{input}"), theme.accent));
            if matches.is_empty() {
                lines.push(rows.muted("no action matches"));
            }
            lines.extend(window(*index, matches.len(), room).map(|i| {
                let (name, description) = matches[i];
                rows.row(i == *index, &format!("{name:<14}{description}"))
            }));
        }
        _ => return,
    }
    let height = (lines.len() as u16).min(area.height);
    let bottom = Rect::new(area.x, area.bottom() - height, area.width, height);
    frame.render_widget(Clear, bottom);
    frame.render_widget(Paragraph::new(lines).style(theme.base), bottom);
}

/// A full page in place of the view and composer.
pub(super) fn page(app: &App, open: &Overlay, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let pose = app.prefs.mascot.then(|| app.pet.frame(app.pet_facts()).0);
    let beside = match open {
        Overlay::NewAgent(_) => Some(("let's make a new friend.", "A name and a purpose.")),
        Overlay::Settings { .. } => Some((
            "make yourself at home.",
            "How ren looks and where it thinks.",
        )),
        Overlay::ConfirmShutdown => Some(("going to sleep?", "Your work is saved.")),
        _ => None,
    };
    let columns = beside.and_then(|words| split(area).map(|parts| (words, parts)));
    let content = match columns {
        Some(((title, subtitle), (side, main))) => {
            introduction(theme, frame, side, pose, title, subtitle);
            readable(main)
        }
        None => area,
    };
    let rows = Rows {
        theme,
        width: usize::from(content.width),
    };
    let room = usize::from(content.height).saturating_sub(1).max(1);

    let (title, lines): (&str, Vec<Line<'static>>) = match open {
        // Setup is its own screen and menus are drawn by `menu`.
        Overlay::Setup(_) | Overlay::AgentPicker { .. } | Overlay::Palette { .. } => return,
        Overlay::Help => (
            "keys",
            KEYS.iter()
                .map(|(key, action)| {
                    Line::from(vec![
                        Span::styled(format!("{key:<14}"), theme.accent),
                        Span::styled(*action, theme.muted),
                    ])
                })
                .collect(),
        ),
        Overlay::NewAgent(form) => {
            let field = |active: bool, name: &str, value: &str| {
                // Long values scroll so the end being typed stays visible.
                let room = rows.width.saturating_sub(12);
                let skip = value.chars().count().saturating_sub(room);
                let value: String = value.chars().skip(skip).collect();
                rows.row(active, &format!("{name:<9}{value}"))
            };
            let mut lines = vec![
                field(!form.on_purpose, "name", &form.name),
                field(form.on_purpose, "purpose", &form.purpose),
                Line::default(),
                rows.muted("workspace model, own conversation, read-only"),
                rows.muted("enter create    esc back"),
            ];
            if let Some(error) = &form.error {
                lines.extend(rows.prose(error, theme.error));
            }
            ("new agent", lines)
        }
        Overlay::Settings { index } => {
            let on = |value: bool| if value { "on" } else { "off" };
            let prefs = app.prefs;
            let model = app.workspace.as_ref().map_or_else(
                || "not set up: enter to choose".to_owned(),
                |w| w.model.describe(),
            );
            let settings = [
                ("theme", prefs.theme.label().to_owned()),
                ("mascot", on(prefs.mascot).to_owned()),
                ("animations", on(prefs.motion).to_owned()),
                ("vim j/k", on(prefs.vim).to_owned()),
                ("keys", "show all shortcuts".to_owned()),
                ("provider", model),
            ];
            let mut lines: Vec<Line<'static>> = window(*index, settings.len(), room)
                .map(|i| {
                    let (name, value) = &settings[i];
                    rows.row(i == *index, &format!("{name:<13}{value}"))
                })
                .collect();
            lines.push(Line::default());
            if let Some(workspace) = &app.workspace {
                let folder = format!("workspace    {} (read-only)", theme.path(&workspace.root));
                lines.push(rows.muted(&folder));
                let privacy = if workspace.model.is_local() {
                    "privacy      prompts stay on this machine"
                } else {
                    "privacy      prompts and files read go to the provider"
                };
                lines.push(rows.muted(privacy));
            }
            lines.push(rows.muted("enter change    esc close"));
            ("settings", lines)
        }
        Overlay::Status(status) => (
            "status",
            status
                .iter()
                .flat_map(|l| rows.prose(l, Style::new()))
                .collect(),
        ),
        Overlay::ConfirmShutdown => {
            let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
            let mut lines = rows.prose(
                &format!(
                    "Stop the background daemon?\n\nUnfinished tasks in this workspace: {working}\
                     \nUnfinished work pauses and resumes the next time you open ren."
                ),
                Style::new(),
            );
            lines.push(Line::default());
            lines.push(rows.muted("enter stop    esc back"));
            ("shutdown", lines)
        }
        Overlay::Question => ("a question", attention::question(app, theme, rows.width)),
        Overlay::Inbox => {
            let mut lines = attention::away(app, theme, rows.width, room);
            if lines.is_empty() {
                lines.push(rows.muted("nothing new since your last visit"));
            }
            ("inbox", lines)
        }
        Overlay::History { index } => {
            let mut lines: Vec<Line<'static>> = window(*index, app.runs.len(), room)
                .map(|i| {
                    let run = &app.runs[i];
                    let nested = if run.parent.is_some() { "  " } else { "" };
                    let text = format!(
                        "{:<10} {nested}@{:<12} {}",
                        run.status.as_str(),
                        run.agent,
                        line(&run.input, 60)
                    );
                    rows.row(i == *index, &text)
                })
                .collect();
            if lines.is_empty() {
                lines.push(rows.muted("no tasks yet"));
            }
            ("history", lines)
        }
        Overlay::Task { run, scroll } => {
            let answer = run.result.as_deref().or(run.error.as_deref());
            let text = format!(
                "@{} {} {}\n\n{} {}\n\n{}",
                run.agent,
                theme.glyphs.sep,
                run.status.as_str(),
                theme.glyphs.pointer,
                run.input,
                answer.unwrap_or_default()
            );
            let width = usize::from(readable(content).width);
            let lines: Vec<Line<'static>> =
                wrap(&text, width).into_iter().map(Line::from).collect();
            let skip = usize::from(*scroll).min(lines.len().saturating_sub(1));
            ("task", lines.into_iter().skip(skip).collect())
        }
    };

    let mut page = vec![Line::styled(title.to_owned(), theme.muted)];
    page.extend(lines);
    // Beside an introduction the controls are centered with it; alone they start at the top.
    let top = if columns.is_some() {
        content.height.saturating_sub(page.len() as u16) / 2
    } else {
        0
    };
    let placed = Rect::new(
        content.x,
        content.y + top,
        content.width,
        content.height - top,
    );
    frame.render_widget(Paragraph::new(page), placed);
}
