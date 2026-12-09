//! Pages that take over the workspace body, and menus that sit above the composer.

use super::{
    app::{App, Overlay, unfinished},
    attention,
    layout::{introduction, readable, split},
    permissions, tasks,
    theme::{Figure, Theme, fit, window, wrap},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

const KEYS: [(&str, &str); 22] = [
    ("enter", "send or open"),
    ("alt+enter", "new line (also ctrl+j)"),
    ("@", "pick an agent, or attach a file (path#10-40)"),
    (
        "/  ctrl+k",
        "find actions, conversations, tasks, memory, files",
    ),
    ("ctrl+left", "move by word; shift selects"),
    ("ctrl+w ctrl+u", "delete a word or to the line start"),
    ("ctrl+p ctrl+n", "earlier and later messages you sent"),
    ("ctrl+e", "write in $EDITOR"),
    ("ctrl+b", "the latest task beside the conversation"),
    ("ctrl+t", "the agent list beside the conversation"),
    ("\\@  \\/", "send a literal @ or /"),
    ("tab", "next view"),
    ("pgup pgdn", "scroll"),
    ("ctrl+o", "show or fold tool steps"),
    ("ctrl+y", "copy an answer or code block"),
    ("ctrl+r", "answers rendered or as written"),
    ("ctrl+g", "say hi to ren, or click it"),
    ("ctrl+a", "answer what an agent is asking"),
    ("t  p  s", "in Team: tasks, permissions, stop"),
    ("esc", "close"),
    ("ctrl+c", "cancel the shown task"),
    ("ctrl+d", "detach; work keeps running"),
];

/// Whether this is a short list that leaves the workspace visible behind it.
pub(super) fn is_menu(open: &Overlay) -> bool {
    matches!(
        open,
        Overlay::AgentPicker { .. } | Overlay::Palette(_) | Overlay::Copy { .. }
    )
}

struct Rows<'a> {
    theme: &'a Theme,
    width: usize,
}

impl Rows<'_> {
    fn row(&self, selected: bool, text: &str) -> Line<'static> {
        self.pictured(selected, None, text)
    }

    fn pictured(&self, selected: bool, face: Option<Span<'static>>, text: &str) -> Line<'static> {
        let g = self.theme.glyphs;
        let taken = 2 + face.as_ref().map_or(0, |f| f.width() + 1);
        let text = fit(text, self.width.saturating_sub(taken), g.ellipsis);
        let pad = " ".repeat(
            self.width
                .saturating_sub(taken + Span::raw(text.as_str()).width()),
        );
        let (mark, style) = if selected {
            (g.pointer, self.theme.accent.patch(self.theme.selected))
        } else {
            (" ", Style::new())
        };
        let mut spans = vec![Span::raw(format!("{mark} "))];
        if let Some(face) = face {
            spans.extend([face, Span::raw(" ")]);
        }
        spans.push(Span::raw(format!("{text}{pad}")));
        Line::from(spans).style(style)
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
        Overlay::AgentPicker {
            filter,
            index,
            files,
            attaching,
            ..
        } => {
            let agents = if *attaching {
                Vec::new()
            } else {
                app.picker_matches(filter)
            };
            let title = if *attaching {
                format!("attach a file  @{filter}")
            } else {
                format!("switch agent or attach a file  @{filter}")
            };
            lines.push(Line::styled(title, theme.accent));
            let count = agents.len() + files.len();
            if count == 0 {
                lines.push(rows.muted("nothing matches"));
            }
            lines.extend(window(*index, count, room).map(|i| match agents.get(i) {
                Some(agent) => {
                    let text = format!("{:<14}{}", agent.name, agent.purpose);
                    rows.pictured(i == *index, app.face(theme, &agent.name), &text)
                }
                None => rows.row(i == *index, &files[i - agents.len()]),
            }));
        }
        Overlay::Palette(finder) => {
            lines.extend(finder.lines(app, theme, rows.width, room));
        }
        Overlay::Copy { index } => {
            let found = app.copyable();
            lines.push(Line::styled(
                "copy  enter takes it, esc closes",
                theme.accent,
            ));
            lines.extend(
                window(*index, found.len(), room).map(|i| rows.row(i == *index, &found[i].0)),
            );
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
    let pose = app
        .prefs
        .mascot
        .then(|| Figure::Ren(app.pet.frame(app.pet_facts()).0));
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
        Overlay::Setup(_)
        | Overlay::AgentPicker { .. }
        | Overlay::Palette(_)
        | Overlay::Copy { .. } => return,
        Overlay::Chats(chats) => ("find previous work", chats.lines(theme, rows.width, room)),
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
                ("MODELS AND PROVIDERS", "model", model),
                (
                    "PERMISSIONS",
                    "permissions",
                    "what each agent may do".to_owned(),
                ),
                (
                    "MEMORY AND LEARNING",
                    "memory",
                    "notes and background learning".to_owned(),
                ),
                ("APPEARANCE", "theme", prefs.theme.label().to_owned()),
                ("APPEARANCE", "mascot", on(prefs.mascot).to_owned()),
                ("APPEARANCE", "animations", on(prefs.motion).to_owned()),
                (
                    "KEYBOARD AND ACCESSIBILITY",
                    "vim j/k",
                    on(prefs.vim).to_owned(),
                ),
                (
                    "KEYBOARD AND ACCESSIBILITY",
                    "keys",
                    "show all shortcuts".to_owned(),
                ),
                (
                    "KEYBOARD AND ACCESSIBILITY",
                    "mouse",
                    format!("{} (click ren)", on(prefs.mouse)),
                ),
                ("RUNTIME", "status", "daemon and resources".to_owned()),
            ];
            let mut lines = Vec::new();
            let mut group = "";
            let visible = if room >= 14 {
                room - 9
            } else {
                room.saturating_sub(1).max(1)
            };
            for i in window(*index, settings.len(), visible) {
                let (heading, name, value) = &settings[i];
                if *heading != group && room >= 14 {
                    group = heading;
                    lines.push(rows.muted(heading));
                }
                lines.push(rows.row(i == *index, &format!("{name:<13}{value}")));
            }
            lines.push(Line::default());
            if let Some(workspace) = &app.workspace {
                let folder = format!("workspace    {} (read-only)", theme.path(&workspace.root));
                lines.push(rows.muted(&folder));
                let privacy = if workspace.model.is_local() {
                    "privacy      prompts and notes stay on this machine"
                } else {
                    "privacy      prompts, notes and files go to the provider"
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
        Overlay::Inbox { index } => {
            let mut lines = attention::away(app, theme, rows.width, room, Some(*index));
            if lines.is_empty() {
                lines.push(rows.muted("nothing new since your last visit"));
            } else {
                lines.push(Line::default());
                lines.push(rows.muted("enter inspect    esc back"));
            }
            ("inbox", lines)
        }
        Overlay::History { query, index } => (
            "tasks",
            tasks::history(app, theme, query, *index, content.width, room),
        ),
        Overlay::Permissions(page) => (
            "permissions",
            permissions::lines(page, theme, readable(content).width, room),
        ),
        Overlay::Task(task) => {
            let title = Rect::new(content.x, content.y, content.width, 1);
            frame.render_widget(Paragraph::new(rows.muted("task")), title);
            let below = Rect::new(
                content.x,
                content.y + 1,
                content.width,
                content.height.saturating_sub(1),
            );
            tasks::draw_page(app, task, theme, frame, readable(below));
            return;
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
