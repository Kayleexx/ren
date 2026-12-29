//! Pages that take over the workspace body, and menus that sit above the composer.

use super::{
    app::{App, Click, Field, Overlay, unfinished},
    attention,
    avatar::Mood,
    changes, creatures, inline,
    layout::{introduction, readable, split},
    permissions, review,
    theme::{Figure, Theme, fit, window, wrap},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

const KEYS: [(&str, &str); 26] = [
    ("enter", "send or open"),
    ("alt+enter", "new line (also ctrl+j)"),
    ("@", "mention an agent or attach a file (path#10-40)"),
    ("/  ctrl+k", "actions, shortcuts and search"),
    ("/goal", "a bigger job: you say yes once and it keeps going"),
    ("ctrl+left", "move by word; shift selects"),
    ("ctrl+w ctrl+u", "delete a word or to the line start"),
    ("ctrl+p ctrl+n", "earlier and later messages you sent"),
    ("ctrl+e", "write in your own text editor"),
    ("ctrl+t", "open or collapse the sidebar"),
    ("\\@  \\/", "send a literal @ or /"),
    ("tab", "home, memory, activity"),
    ("pgup pgdn", "scroll"),
    ("ctrl+o", "pick a step and see its details"),
    ("ctrl+y", "copy an answer or code block"),
    ("ctrl+r", "answers rendered or as written"),
    ("ctrl+g", "say hi to ren, or click it"),
    ("ctrl+a", "answer what an agent is asking"),
    ("alt+t p s", "on an agent: tasks, permissions, stop"),
    ("alt+y n", "in Memory: accept or reject a suggestion"),
    (
        "alt+l d",
        "in Memory: automatic learning; tidy up once it is on",
    ),
    ("esc", "close"),
    ("ctrl+l", "everything the shown task did"),
    ("alt+x", "on a task page: delete it for good"),
    ("ctrl+c", "stop the shown task"),
    ("ctrl+d", "leave; work keeps running"),
];

/// Whether this is a short list that leaves the workspace visible behind it.
pub(super) fn is_menu(open: &Overlay) -> bool {
    matches!(open, Overlay::Palette(_) | Overlay::Copy { .. })
}

pub(super) struct Rows<'a> {
    pub(super) theme: &'a Theme,
    pub(super) width: usize,
}

impl Rows<'_> {
    pub(super) fn row(&self, selected: bool, text: &str) -> Line<'static> {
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

    pub(super) fn prose(&self, text: &str, style: Style) -> Vec<Line<'static>> {
        wrap(text, self.width)
            .into_iter()
            .map(|line| Line::styled(line, style))
            .collect()
    }

    pub(super) fn muted(&self, text: &str) -> Line<'static> {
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
        Overlay::Goal { .. } => Some(("a bigger job.", "Say yes once; it keeps going.")),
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
    let mut answers: Vec<inline::Hit> = Vec::new();
    let rows = Rows {
        theme,
        width: usize::from(content.width),
    };
    let room = usize::from(content.height).saturating_sub(1).max(1);

    let (title, lines): (&str, Vec<Line<'static>>) = match open {
        // Setup is its own screen and menus are drawn by `menu`.
        Overlay::Setup(_)
        | Overlay::Palette(_)
        | Overlay::Copy { .. }
        | Overlay::History { .. }
        | Overlay::Task(_) => return,
        Overlay::Chats(chats) => ("chats", chats.lines(theme, rows.width, room)),
        Overlay::Help(_) => (
            "keys",
            KEYS.iter()
                .map(|(key, action)| {
                    Line::from(vec![
                        Span::styled(format!("{key:<14}"), theme.accent),
                        Span::styled(
                            fit(action, rows.width.saturating_sub(14), theme.glyphs.ellipsis),
                            theme.muted,
                        ),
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
                    "same model as this folder, its own chat, asks before it changes files",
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
                ("WHO DOES THE THINKING", "model", model),
                (
                    "PERMISSIONS",
                    "permissions",
                    "what each agent may do".to_owned(),
                ),
                (
                    "PERMISSIONS",
                    "test check",
                    app.workspace
                        .as_ref()
                        .and_then(|w| {
                            let more = match w.also.len() {
                                0 => String::new(),
                                n => format!(" and {n} more"),
                            };
                            w.test.as_ref().map(|test| format!("{test}{more}"))
                        })
                        .unwrap_or_else(|| "off".to_owned()),
                ),
                (
                    "PERMISSIONS",
                    "web search",
                    app.workspace
                        .as_ref()
                        .and_then(|w| w.search.clone())
                        .unwrap_or_else(|| "off".to_owned()),
                ),
                (
                    "MEMORY AND LEARNING",
                    "memory",
                    "notes and automatic learning".to_owned(),
                ),
                ("APPEARANCE", "theme", prefs.theme.label().to_owned()),
                ("APPEARANCE", "the cat", on(prefs.mascot).to_owned()),
                ("APPEARANCE", "animations", on(prefs.motion).to_owned()),
                (
                    "KEYBOARD AND ACCESSIBILITY",
                    "j and k",
                    format!("{} (they move up and down in lists)", on(prefs.vim)),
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
                (
                    "BEHIND THE SCENES",
                    "status",
                    "is everything running well".to_owned(),
                ),
                (
                    "YOU",
                    "your name",
                    if prefs.name.is_empty() {
                        "not set".to_owned()
                    } else {
                        prefs.name.clone()
                    },
                ),
                (
                    "NOTIFICATIONS",
                    "updates",
                    if prefs.quiet {
                        "quiet: only what needs you".to_owned()
                    } else {
                        "all".to_owned()
                    },
                ),
                (
                    "EXTRAS",
                    "show all",
                    if prefs.everything {
                        "memory, activity and every action are always shown".to_owned()
                    } else {
                        "off: memory, activity and goals appear once you need them".to_owned()
                    },
                ),
            ];
            let mut lines = Vec::new();
            let mut group = "";
            let own = app.agents.iter().filter(|a| a.model.is_some()).count();
            let headed = |shown: std::ops::Range<usize>| {
                let rows = shown.len();
                let mut names: Vec<&str> = settings[shown].iter().map(|s| s.0).collect();
                names.dedup();
                rows + names.len()
            };
            let visible = if room >= 14 {
                (1..=settings.len())
                    .rev()
                    .find(|n| headed(window(*index, settings.len(), *n)) + own + 4 <= room)
                    .unwrap_or(1)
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
                let folder = format!("this folder  {}", theme.path(&workspace.root));
                lines.push(rows.muted(&folder));
                let privacy = if workspace.model.is_local() {
                    "privacy      what you write goes to the model server on this computer"
                } else {
                    "privacy      what you write, and the notes and files it needs, go to the model's provider"
                };
                lines.push(rows.muted(privacy));
                for agent in &app.agents {
                    if let Some(own) = &agent.model {
                        let line = format!("@{:<12}{}", agent.name, own.settings.describe());
                        lines.push(rows.muted(&line));
                    }
                }
            }
            lines.push(rows.muted("enter change    esc close"));
            ("settings", lines)
        }
        Overlay::Status(status, _) => {
            let mut lines: Vec<Line<'static>> = status
                .iter()
                .flat_map(|l| rows.prose(l, Style::new()))
                .collect();
            let turn = if app.prefs.usage { "hide" } else { "show" };
            lines.push(Line::default());
            lines.push(rows.muted(&format!("alt+u {turn} the live usage gauge    esc close")));
            ("status", lines)
        }
        Overlay::YourName(name) => (
            "your name",
            vec![
                rows.row(true, name),
                Line::default(),
                rows.muted("only used to greet you, and kept on this computer"),
                rows.muted("leave it empty for no name    enter save    esc back"),
            ],
        ),
        Overlay::TestCommand(command) => {
            let room = rows.width.saturating_sub(4);
            let skip = command.chars().count().saturating_sub(room);
            let tail: String = command.chars().skip(skip).collect();
            let mut lines = vec![rows.row(true, &tail), Line::default()];
            lines.extend(rows.prose(
                "When a task changes files here, Ren runs this command to check them, for \
                 example `python3 -m unittest` or `cargo test`.",
                theme.muted,
            ));
            lines.extend(rows.prose(
                "It runs in a closed box: no network, no home folder, and nothing it writes \
                 reaches your project. The agent cannot change it.",
                theme.muted,
            ));
            lines.extend(rows.prose(
                "Type `name: command` to add one that must also pass, `name:` to remove it.",
                theme.muted,
            ));
            for named in app.workspace.iter().flat_map(|w| &w.also) {
                lines.extend(rows.prose(&format!("also  {named}"), theme.muted));
            }
            lines.push(Line::default());
            lines.push(rows.muted("empty turns it off    enter save    esc back"));
            ("test check", lines)
        }
        Overlay::Search(service) => {
            let mut lines = vec![rows.row(true, service), Line::default()];
            lines.extend(rows.prose(
                "Type `tavily` (it uses your TAVILY_API_KEY) or the address of a SearXNG \
                 server, such as `http://127.0.0.1:8888`.",
                theme.muted,
            ));
            lines.extend(rows.prose(
                "Agents then search by themselves. You see every search. One that holds a key \
                 or a long piece copied from your files is not sent.",
                theme.muted,
            ));
            lines.push(Line::default());
            lines.push(rows.muted("empty turns it off    enter save    esc back"));
            ("web search", lines)
        }
        Overlay::Goal {
            goal,
            preset,
            review,
            direct,
        } => (
            "goal",
            super::objective::card(app, &rows, goal, *preset, *review, *direct, room),
        ),
        Overlay::ConfirmShutdown => {
            let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
            let mut lines = rows.prose(
                &format!(
                    "Stop Ren completely?\n\nUnfinished tasks in this folder: {working}\
                     \nThey pause now and go on the next time you open ren."
                ),
                Style::new(),
            );
            lines.push(Line::default());
            lines.push(rows.muted("enter stop    esc back"));
            ("stop ren", lines)
        }
        Overlay::Bypass(chosen) => ("bypass", changes::warning(&rows, app, *chosen)),
        Overlay::Undo(asked) => {
            let (mut lines, foot) = changes::undoing(&rows, asked);
            let shown = room.saturating_sub(foot.len() + 2).max(1);
            let furthest = lines.len().saturating_sub(shown);
            app.furthest.set(furthest);
            lines.drain(..asked.skip.min(furthest));
            if lines.len() > shown {
                lines.truncate(shown);
                lines.push(rows.muted("more below: arrows or pgdn"));
            }
            lines.extend(foot);
            ("undo", lines)
        }
        Overlay::Undone(view) => ("undo", changes::undone(&rows, view)),
        Overlay::Applied(view) => ("apply", review::carried(theme, view, rows.width)),
        Overlay::Review(open) => {
            let (lines, found) = review::draw(app, theme, open, rows.width, room);
            answers = found;
            ("changes", lines)
        }
        Overlay::Sure(sure) => ("are you sure?", super::sure::draw(&rows, sure)),
        Overlay::Question(operation, skip) => {
            let mut lines = attention::question(app, theme, rows.width, *operation);
            if let Some(approval) = app.attention.approval(*operation) {
                let chosen = app.chosen(*operation);
                let about = match app.answerable(approval) {
                    true => rows.prose(&inline::about(approval, chosen, true), theme.muted),
                    false => Vec::new(),
                };
                let shown = room.saturating_sub(about.len() + 4).max(1);
                let furthest = lines.len().saturating_sub(shown);
                app.furthest.set(furthest);
                if furthest > 0 {
                    lines.drain(..(*skip).min(furthest));
                    let more = lines.len() > shown;
                    lines.truncate(shown);
                    if more {
                        lines.push(rows.muted("more below: arrows or pgdn"));
                    }
                }
                lines.push(Line::default());
                if app.answerable(approval) {
                    lines.extend(about);
                    let names = inline::answers(approval);
                    let (row, found) = inline::buttons(theme, &names, chosen, usize::MAX, |n| {
                        Click::Decide(*operation, n)
                    });
                    lines.extend(row);
                    answers = found;
                }
            }
            ("a question", lines)
        }
        Overlay::Plan(plan) => {
            let (lines, found) = plan.draw(&rows, room);
            spots = found;
            ("change the goal", lines)
        }
        Overlay::Permissions(page) => (
            "permissions",
            permissions::lines(
                page,
                theme,
                readable(content).width,
                room,
                app.bypass_on(&page.agent),
                app.agents
                    .iter()
                    .any(|a| a.name == page.agent && a.bypassed),
            ),
        ),
    };

    let mut lines = lines;
    if let Overlay::Help(skip) | Overlay::Status(_, skip) = open {
        let fits = lines.len() <= room;
        let shown = if fits {
            room
        } else {
            room.saturating_sub(1).max(1)
        };
        let furthest = lines.len().saturating_sub(shown);
        app.furthest.set(furthest);
        lines.drain(..(*skip).min(furthest));
        if lines.len() > shown {
            lines.truncate(shown);
            lines.push(rows.muted("more below: arrows or pgdn"));
        }
    }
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
        for (_, offset, width, click) in answers {
            let spot = Rect::new(placed.x + offset, placed.y + button_row, width, 1);
            theme.target(spot.intersection(placed), click);
        }
        for (offset, width, code) in spots {
            let spot = Rect::new(placed.x + offset, placed.y + button_row, width, 1);
            theme.target(spot.intersection(placed), super::app::Click::Key(code));
        }
    }
}
