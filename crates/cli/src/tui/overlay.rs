//! Pages that take over the workspace body, and menus that sit above the composer.

use super::{
    app::{App, Field, Overlay, unfinished},
    attention,
    avatar::Mood,
    creatures,
    layout::{introduction, readable, split},
    permissions,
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
    ("@", "mention an agent or attach a file (path#10-40)"),
    ("/  ctrl+k", "actions; search everything"),
    ("ctrl+left", "move by word; shift selects"),
    ("ctrl+w ctrl+u", "delete a word or to the line start"),
    ("ctrl+p ctrl+n", "earlier and later messages you sent"),
    ("ctrl+e", "write in $EDITOR"),
    ("ctrl+t", "open or collapse the sidebar (also ctrl+b)"),
    ("\\@  \\/", "send a literal @ or /"),
    ("tab", "next view"),
    ("pgup pgdn", "scroll"),
    ("ctrl+o", "pick a tool step and open it"),
    ("ctrl+y", "copy an answer or code block"),
    ("ctrl+r", "answers rendered or as written"),
    ("ctrl+g", "say hi to ren, or click it"),
    ("ctrl+a", "answer what an agent is asking"),
    ("t  p  s", "in Team: tasks, permissions, stop"),
    ("esc", "close"),
    ("ctrl+l", "runs: what the shown task did"),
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
        Overlay::AgentPicker { filter, index } => {
            let agents = app.picker_matches(filter);
            lines.push(Line::styled(
                format!("switch agent  {filter}"),
                theme.accent,
            ));
            if agents.is_empty() {
                lines.push(rows.muted("nothing matches"));
            }
            lines.extend(window(*index, agents.len(), room).map(|i| {
                let agent = agents[i];
                let text = format!("{:<14}{}", agent.name, agent.purpose);
                rows.pictured(i == *index, app.face(theme, &agent.name), &text)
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
    let chosen = match open {
        Overlay::NewAgent(form) => form.avatar(),
        _ => None,
    };
    let pose = app.prefs.mascot.then(|| match chosen {
        Some(avatar) => Figure::Agent {
            avatar,
            mood: Mood::Resting,
            clock: None,
            changed: None,
            greeted: None,
        },
        None => Figure::Ren(app.pet.frame(app.pet_facts()).0),
    });
    let beside = match open {
        Overlay::NewAgent(form) if form.editing.is_some() => {
            Some(("a little change.", "Same agent, same memory."))
        }
        Overlay::NewAgent(_) => Some(("let's make a new friend.", "A name and a purpose.")),
        Overlay::Settings { .. } => Some((
            "make yourself at home.",
            "How ren looks and where it thinks.",
        )),
        Overlay::ConfirmShutdown => Some(("going to sleep?", "Your work is saved.")),
        Overlay::Goal { .. } => Some(("a bigger job.", "Approve it once; ren keeps going.")),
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
    let mut spots: Vec<(u16, u16, ratatui::crossterm::event::KeyCode)> = Vec::new();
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
        | Overlay::Copy { .. }
        | Overlay::History { .. }
        | Overlay::Task(_) => return,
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
            let editing = form.editing.is_some();
            let mut lines = vec![
                field(form.field == Field::Name, "name", &form.name),
                field(form.field == Field::Purpose, "purpose", &form.purpose),
            ];
            if !form.fixed_look() {
                let species = match form.creature {
                    Some(creature) => creatures::NAMES
                        .get(usize::from(creature))
                        .copied()
                        .unwrap_or("surprise me"),
                    None if editing => "as now",
                    None => "surprise me",
                };
                let (left, right) = if theme.unicode {
                    ('‹', '›')
                } else {
                    ('<', '>')
                };
                let active = form.field == Field::Creature;
                lines.push(field(
                    active,
                    "creature",
                    &format!("{left} {species} {right}"),
                ));
                if let Some(avatar) = form.avatar() {
                    lines.push(Line::from(vec![
                        Span::raw("           "),
                        theme.face(avatar, Mood::Resting, None),
                    ]));
                }
            }
            lines.push(Line::default());
            let (kept, save) = if editing {
                ("running tasks keep their old purpose", "enter save")
            } else {
                (
                    "workspace model, own conversation, read-only",
                    "enter create",
                )
            };
            lines.push(rows.muted(kept));
            lines.push(rows.muted("tab next field    left/right creature"));
            lines.push(rows.muted(&format!("{save}    esc back")));
            if let Some(error) = &form.error {
                lines.extend(rows.prose(error, theme.error));
            }
            (if editing { "edit agent" } else { "new agent" }, lines)
        }
        Overlay::Settings { index } => {
            let on = |value: bool| if value { "on" } else { "off" };
            let prefs = &app.prefs;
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
                (
                    "YOU",
                    "your name",
                    if prefs.name.is_empty() {
                        "not set".to_owned()
                    } else {
                        prefs.name.clone()
                    },
                ),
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
        Overlay::YourName(name) => (
            "your name",
            vec![
                rows.row(true, name),
                Line::default(),
                rows.muted("only used to greet you, and kept on this computer"),
                rows.muted("leave it empty for no name    enter save    esc back"),
            ],
        ),
        Overlay::Goal { goal, preset } => ("objective", goal_card(app, &rows, goal, *preset)),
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
        Overlay::Question(operation) => {
            let mut lines = attention::question(app, theme, rows.width, *operation);
            if let Some(approval) = app.attention.approval(*operation) {
                let (row, found) = attention::buttons(theme, approval.kind);
                lines.push(Line::default());
                lines.push(row);
                spots = found;
            }
            ("a question", lines)
        }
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
        Overlay::Permissions(page) => (
            "permissions",
            permissions::lines(page, theme, readable(content).width, room),
        ),
    };

    let mut page = vec![Line::styled(title.to_owned(), theme.muted)];
    page.extend(lines);
    let button_row = page.len() as u16 - 1;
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
    if button_row < placed.height {
        for (offset, width, code) in spots {
            let spot = Rect::new(placed.x + offset, placed.y + button_row, width, 1);
            theme.target(spot.intersection(placed), super::app::Click::Key(code));
        }
    }
}

fn goal_card(app: &App, rows: &Rows<'_>, goal: &str, chosen: usize) -> Vec<Line<'static>> {
    let mut lines = rows.prose(goal, Style::new());
    lines.push(Line::default());
    let Some(model) = app.workspace.as_ref().map(|w| &w.model) else {
        return lines;
    };
    let mut choices = Vec::new();
    for (index, preset) in protocol::Preset::ALL.iter().enumerate() {
        let label = format!(" {} ", preset.label());
        let style = if index == chosen {
            rows.theme.selected
        } else {
            rows.theme.muted
        };
        choices.push(Span::styled(label, style));
        choices.push(Span::raw("  "));
    }
    lines.push(Line::from(choices));
    lines.push(Line::default());
    let budget = protocol::Preset::ALL[chosen].budget(model);
    let calls = budget
        .calls
        .map_or("no limit".to_owned(), |c| c.to_string());
    for line in [
        format!("up to {} tokens", grouped(budget.tokens)),
        format!("up to {calls} model calls"),
        format!("up to {} of working time", minutes(budget.active_secs)),
        format!("{} helpers at once", budget.helpers),
    ] {
        lines.push(rows.row(false, &line));
    }
    lines.push(Line::default());
    let cost = if model.is_local() {
        "Runs on this computer."
    } else {
        "The limit is in tokens; ren cannot see this provider's prices."
    };
    lines.extend(rows.prose(
        &format!(
            "@{} plans the work, asks helpers when it helps, and keeps going until it is done, \
             runs out of budget or needs you. Pause, raise or stop it from the task page. {cost}",
            app.selected
        ),
        rows.theme.muted,
    ));
    lines.push(Line::default());
    lines.push(rows.muted("left/right budget    enter start    esc back"));
    lines
}

fn grouped(n: u64) -> String {
    match n {
        n if n >= 1_000_000 => format!("{:.1}M", n as f64 / 1e6),
        n if n >= 1_000 => format!("{}k", n / 1_000),
        n => n.to_string(),
    }
}

fn minutes(secs: u64) -> String {
    match secs / 60 {
        m if m >= 60 && m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}
