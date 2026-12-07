//! Rendering. Every string from the daemon or a model is cleaned before it reaches the terminal.

use super::{
    app::{App, Overlay, View, matching_actions, unfinished},
    setup::{FIELDS, REMOTE, Setup, Step},
};
use crate::output::{clean, line};
use protocol::{ModelSettings, Role, state::RunState};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

#[derive(Debug)]
pub(super) struct Theme {
    base: Style,
    accent: Style,
    muted: Style,
    attention: Style,
    error: Style,
    unicode: bool,
}

impl Theme {
    pub(super) fn detect(no_color: bool, env: impl Fn(&str) -> Option<String>) -> Self {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .iter()
            .find_map(|name| env(name).filter(|v| !v.is_empty()))
            .unwrap_or_default()
            .to_ascii_uppercase();
        let unicode = locale.contains("UTF-8") || locale.contains("UTF8");
        let plain = Style::new();
        if no_color || env("NO_COLOR").is_some_and(|v| !v.is_empty()) {
            // Weight carries the distinctions that color would.
            let bold = plain.add_modifier(Modifier::BOLD);
            return Self {
                base: plain,
                accent: bold,
                muted: plain.add_modifier(Modifier::DIM),
                attention: bold,
                error: bold,
                unicode,
            };
        }
        let exact =
            env("COLORTERM").is_some_and(|v| v.contains("truecolor") || v.contains("24bit"));
        let color = |rgb: u32, named: Color| {
            let [_, r, g, b] = rgb.to_be_bytes();
            Style::new().fg(if exact { Color::Rgb(r, g, b) } else { named })
        };
        let base = if exact {
            color(0x00E4_E7E5, Color::Reset).bg(Color::Rgb(0x10, 0x11, 0x12))
        } else {
            plain
        };
        Self {
            base,
            accent: color(0x00C9_F49B, Color::Green),
            muted: color(0x0085_8D90, Color::DarkGray),
            attention: color(0x00E4_BD77, Color::Yellow),
            error: color(0x00D9_8A8A, Color::Red),
            unicode,
        }
    }

    fn sprite(&self) -> [&'static str; 3] {
        if self.unicode {
            ["   ▄   ▄   ", "  █ ▪ ▪ █  ", "   ▀▀▀▀▀   "]
        } else {
            ["   /\\_/\\   ", "  ( o.o )  ", "   > ^ <   "]
        }
    }
}

/// Wraps to `width` cells, breaking long words.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for paragraph in clean(text).split('\n') {
        let mut current = String::new();
        let mut used = 0;
        for word in paragraph.split_inclusive(' ') {
            let size = Span::raw(word).width();
            if used + size > width && used > 0 {
                lines.push(std::mem::take(&mut current));
                used = 0;
            }
            if size > width {
                for c in word.chars() {
                    let size = Span::raw(c.to_string()).width();
                    if used + size > width {
                        lines.push(std::mem::take(&mut current));
                        used = 0;
                    }
                    current.push(c);
                    used += size;
                }
            } else {
                current.push_str(word);
                used += size;
            }
        }
        lines.push(current);
    }
    lines
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    frame.render_widget(Block::new().style(theme.base), frame.area());
    let area = frame.area().inner(ratatui::layout::Margin::new(1, 0));
    let composer_lines = wrap(&app.composer, usize::from(area.width).saturating_sub(4))
        .len()
        .min(5) as u16;
    let [header, tabs, body, status, composer, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(2),
        Constraint::Min(1),
        Constraint::Length(1),
        Constraint::Length(composer_lines + 2),
        Constraint::Length(1),
    ])
    .areas(area);

    draw_header(app, theme, frame, header, tabs);
    match app.view {
        View::Work => draw_work(app, theme, frame, body),
        View::Team => draw_team(app, theme, frame, body),
        View::Memory => {
            let text = [
                "memory",
                "",
                "Memory is not available yet.",
                "Each agent already keeps its own conversation.",
            ];
            let lines: Vec<Line<'_>> = text.into_iter().map(Line::from).collect();
            frame.render_widget(Paragraph::new(lines).style(theme.muted), body);
        }
    }
    draw_status(app, theme, frame, status);
    if app.view == View::Work {
        draw_composer(app, theme, frame, composer);
    }
    let hint = "ctrl+k actions · tab views · ? help · ctrl+d detach";
    frame.render_widget(Paragraph::new(hint).style(theme.muted), footer);

    if let Some(overlay) = &app.overlay {
        draw_overlay(app, theme, frame, overlay);
    }
}

fn draw_header(app: &App, theme: &Theme, frame: &mut Frame<'_>, header: Rect, tabs: Rect) {
    let (root, place) = app.workspace.as_ref().map_or_else(
        || (String::new(), ""),
        |w| {
            let place = match &w.model {
                ModelSettings::Mock { .. } => "mock (not a live model)",
                model if model.is_local() => "local",
                ModelSettings::OpenaiCompatible { .. } => "cloud",
            };
            (w.root.display().to_string(), place)
        },
    );
    let title = Line::from(vec![
        Span::styled("ren. ", theme.accent),
        Span::styled(line(&root, 48), theme.muted),
        Span::styled(format!("  {place}"), theme.muted),
    ]);
    frame.render_widget(Paragraph::new(title), header);
    let spans: Vec<Span<'_>> = [
        (View::Work, "work"),
        (View::Memory, "memory"),
        (View::Team, "team"),
    ]
    .into_iter()
    .map(|(view, name)| {
        if view == app.view {
            Span::styled(format!("[{name}]  "), theme.accent)
        } else {
            Span::styled(format!(" {name}   "), theme.muted)
        }
    })
    .collect();
    frame.render_widget(
        Paragraph::new(Line::from(spans)).block(
            Block::new()
                .borders(Borders::BOTTOM)
                .border_style(theme.muted),
        ),
        tabs,
    );
}

fn draw_work(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let width = usize::from(area.width).saturating_sub(2);
    let mut lines: Vec<Line<'_>> = Vec::new();
    let mut push = |text: &str, prefix: &str, style: Style| {
        for (number, part) in wrap(text, width.saturating_sub(prefix.len()))
            .into_iter()
            .enumerate()
        {
            let lead = if number == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(prefix.chars().count())
            };
            lines.push(Line::from(vec![
                Span::styled(lead, theme.muted),
                Span::styled(part, style),
            ]));
        }
    };

    if app.conversation.is_empty() {
        let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
        let greeting = if app.runs.is_empty() {
            "hey, I'm ren.".to_owned()
        } else if working == 0 {
            "hey, you're back.".to_owned()
        } else {
            format!("hey, you're back. {working} working · progress saved")
        };
        for (row, art) in theme.sprite().into_iter().enumerate() {
            let text = if row == 1 { greeting.as_str() } else { "" };
            push(text, art, theme.base);
        }
        push("", "", theme.base);
        if app.runs.is_empty() {
            push("Try asking:", "", theme.muted);
            push("what is in this folder?", "  ", theme.base);
            push("summarize the README", "  ", theme.base);
        } else {
            for run in app.runs.iter().take(8) {
                push(
                    &format!(
                        "{}  @{} · {}",
                        line(&run.input, 48),
                        run.agent,
                        run.status.as_str()
                    ),
                    "  ",
                    theme.base,
                );
            }
        }
    }

    for (position, message) in app.conversation.iter().enumerate() {
        match message.role {
            Role::User => {
                push("", "", theme.base);
                push(&message.content, "> ", theme.accent);
            }
            Role::Assistant => {
                for tool in &message.tools {
                    push(&line(tool, 100), "  · ", theme.muted);
                }
                if !message.content.is_empty() {
                    push(&message.content, "  ", theme.base);
                }
            }
            Role::System | Role::Tool => {}
        }
        if app
            .conversation
            .get(position + 1)
            .is_some_and(|next| next.run == message.run)
        {
            continue;
        }
        match message.run_status {
            RunState::Failed => {
                let reason = app
                    .runs
                    .iter()
                    .find(|r| r.id == message.run)
                    .and_then(|r| r.error.as_deref())
                    .unwrap_or("task failed");
                push(reason, "  ! ", theme.error);
            }
            RunState::Cancelled => push("cancelled", "  ! ", theme.attention),
            RunState::Queued => {
                let waiting = app
                    .live
                    .get(&message.run)
                    .and_then(|l| l.waiting.as_deref());
                push(waiting.unwrap_or("queued"), "  … ", theme.muted);
            }
            RunState::Running | RunState::Waiting => {
                if let Some(live) = app.live.get(&message.run) {
                    for activity in &live.activity {
                        push(&line(activity, 100), "  ", theme.muted);
                    }
                    if !live.draft.is_empty() {
                        push("draft · not yet accepted", "  ", theme.attention);
                        push(&live.draft, "  ", theme.muted);
                    }
                }
                let waiting = app
                    .live
                    .get(&message.run)
                    .and_then(|l| l.waiting.as_deref());
                push(waiting.unwrap_or("working"), "  … ", theme.muted);
            }
            RunState::Completed => {}
        }
    }
    let height = usize::from(area.height);
    let hidden = lines.len().saturating_sub(height);
    let top = hidden.saturating_sub(usize::from(app.scroll));
    let visible: Vec<Line<'_>> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

fn draw_team(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let mut lines = vec![Line::styled("team", theme.muted), Line::default()];
    let rows = app
        .agents
        .iter()
        .map(|agent| {
            format!(
                "@{:<12} {:<8} {}",
                agent.name,
                agent.status.as_str(),
                line(&agent.purpose, 60)
            )
        })
        .chain(std::iter::once("+ new".to_owned()));
    for (index, row) in rows.enumerate() {
        let selected = index == app.team_index;
        let style = if selected { theme.accent } else { theme.base };
        let mark = if selected { "> " } else { "  " };
        lines.push(Line::styled(format!("{mark}{row}"), style));
    }
    let skip = (app.team_index + 3).saturating_sub(usize::from(area.height));
    let visible: Vec<Line<'_>> = lines.into_iter().skip(skip).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

fn draw_status(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let (text, style) = if app.offline {
        (
            "offline: showing last known state · ctrl+r reconnects".to_owned(),
            theme.error,
        )
    } else if app.sending {
        ("saving…".to_owned(), theme.muted)
    } else if let Some(notice) = &app.notice {
        (line(notice, usize::from(area.width)), theme.attention)
    } else {
        (String::new(), theme.muted)
    };
    frame.render_widget(Paragraph::new(text).style(style), area);
}

fn draw_composer(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let width = usize::from(area.width).saturating_sub(2);
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("@{}", app.selected), theme.accent),
        Span::styled("  read-only", theme.muted),
    ])];
    let wrapped = wrap(&app.composer, width.saturating_sub(2));
    let skip = wrapped.len().saturating_sub(5);
    for (number, part) in wrapped.into_iter().enumerate().skip(skip) {
        let mark = if number == 0 { "> " } else { "  " };
        lines.push(Line::from(format!("{mark}{part}")));
    }
    if let Some(last) = lines.last()
        && app.overlay.is_none()
    {
        let x = area.x + (last.width() as u16).min(area.width.saturating_sub(1));
        let y = area.y + (lines.len() as u16 - 1).min(area.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_overlay(app: &App, theme: &Theme, frame: &mut Frame<'_>, overlay: &Overlay) {
    let outer = frame.area();
    let width = outer.width.saturating_sub(4).min(76);
    let height = outer.height.saturating_sub(2).min(20);
    let area = Rect::new(
        (outer.width - width) / 2,
        (outer.height - height) / 2,
        width,
        height,
    );
    let inner = usize::from(width).saturating_sub(4);
    let choice = |selected: bool, text: String| {
        let (mark, style) = if selected {
            ("> ", theme.accent)
        } else {
            ("  ", theme.base)
        };
        Line::styled(format!("{mark}{}", line(&text, inner)), style)
    };
    let (title, lines) = match overlay {
        Overlay::Help => (
            "help",
            [
                "enter       send / open",
                "alt+enter   new line",
                "@           pick an agent",
                "/  ctrl+k   actions",
                "\\@ \\/       send a literal @ or /",
                "tab         next view",
                "pgup pgdn   scroll",
                "esc         close",
                "ctrl+c      cancel the shown task",
                "ctrl+d      detach (work keeps running)",
                "ctrl+z      suspend",
            ]
            .into_iter()
            .map(Line::from)
            .collect(),
        ),
        Overlay::ConfirmShutdown => {
            let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
            let text = format!(
                "Stop the background daemon?\n\nUnfinished tasks in this workspace: {working}\n\
                 Unfinished work pauses and resumes the next time you open ren.\n\n\
                 [enter] stop    [esc] back"
            );
            (
                "shutdown",
                wrap(&text, inner).into_iter().map(Line::from).collect(),
            )
        }
        Overlay::Status(lines) => (
            "status",
            lines
                .iter()
                .flat_map(|l| wrap(l, inner))
                .map(Line::from)
                .collect(),
        ),
        Overlay::History { index } => {
            let room = usize::from(height).saturating_sub(2).max(1);
            let skip = (index + 1).saturating_sub(room);
            let mut lines: Vec<Line<'_>> = app
                .runs
                .iter()
                .enumerate()
                .skip(skip)
                .take(room)
                .map(|(i, run)| choice(i == *index, crate::output::run_line(run)))
                .collect();
            if lines.is_empty() {
                lines.push(Line::styled("no tasks yet", theme.muted));
            }
            ("history · enter opens", lines)
        }
        Overlay::Task { run, scroll } => {
            let answer = run.result.as_deref().or(run.error.as_deref());
            let text = format!(
                "@{} · {}\n\n> {}\n\n{}",
                run.agent,
                run.status.as_str(),
                run.input,
                answer.unwrap_or_default()
            );
            let wrapped = wrap(&text, inner);
            let last = wrapped.len().saturating_sub(1);
            let lines = wrapped
                .into_iter()
                .skip(usize::from(*scroll).min(last))
                .map(Line::from)
                .collect();
            ("task · arrows scroll", lines)
        }
        Overlay::AgentPicker { filter, index } => {
            let mut lines = vec![Line::from(format!("@{filter}"))];
            lines.extend(
                app.picker_matches(filter)
                    .iter()
                    .enumerate()
                    .map(|(i, agent)| {
                        choice(i == *index, format!("{:<12} {}", agent.name, agent.purpose))
                    }),
            );
            ("agent", lines)
        }
        Overlay::Palette { input, index } => {
            let mut lines = vec![Line::from(format!("/{input}"))];
            lines.extend(matching_actions(input).into_iter().enumerate().map(
                |(i, (name, description))| choice(i == *index, format!("{name:<14} {description}")),
            ));
            ("actions", lines)
        }
        Overlay::NewAgent(form) => {
            let mut lines = vec![
                Line::from("let's make a new friend."),
                Line::default(),
                choice(!form.on_purpose, format!("Name     {}", form.name)),
                choice(form.on_purpose, format!("Purpose  {}", form.purpose)),
                Line::default(),
                Line::styled(
                    "Workspace model · private conversation · read-only access",
                    theme.muted,
                ),
                Line::styled("[enter] create    [esc] back", theme.muted),
            ];
            if let Some(error) = &form.error {
                lines.push(Line::styled(line(error, inner), theme.error));
            }
            ("new agent", lines)
        }
        Overlay::Setup(setup) => ("setup", setup_lines(app, theme, setup, inner, height)),
    };
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .title(format!(" {title} "))
        .border_style(theme.muted)
        .style(theme.base);
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn setup_lines<'a>(
    app: &App,
    theme: &Theme,
    setup: &Setup,
    width: usize,
    height: u16,
) -> Vec<Line<'a>> {
    let mut lines: Vec<Line<'a>> = Vec::new();
    let row = |selected: bool, text: String| {
        let (mark, style) = if selected {
            ("> ", theme.accent)
        } else {
            ("  ", theme.base)
        };
        Line::styled(
            format!("{mark}{}", line(&text, width.saturating_sub(2))),
            style,
        )
    };
    let note = |lines: &mut Vec<Line<'a>>, text: &str, style: Style| {
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|l| Line::styled(l, style)),
        );
    };
    if let Some(error) = &setup.error {
        note(&mut lines, error, theme.error);
    }
    match &setup.step {
        Step::Choose { index } => {
            note(&mut lines, "Where should the model run?", theme.base);
            if setup.discovering {
                note(&mut lines, "looking for local servers…", theme.muted);
            } else if setup.local.is_empty() {
                note(
                    &mut lines,
                    "No local models found (Ollama, LM Studio). r looks again.",
                    theme.muted,
                );
            }
            let rows: Vec<String> = setup
                .local
                .iter()
                .map(|c| format!("{}  ({})", c.model, c.detail))
                .chain(REMOTE.iter().map(|(label, _, _)| (*label).to_owned()))
                .collect();
            let room = usize::from(height).saturating_sub(lines.len() + 3).max(1);
            let skip = (*index + 1).saturating_sub(room);
            lines.extend(
                rows.into_iter()
                    .enumerate()
                    .skip(skip)
                    .take(room)
                    .map(|(i, text)| row(i == *index, text)),
            );
        }
        Step::Form { values, field } => {
            for (i, (label, value)) in FIELDS.iter().zip(values).enumerate() {
                lines.push(row(i == *field, format!("{label:<13} {value}")));
            }
            note(
                &mut lines,
                "Prompts and files the agent reads are sent to this server. \
                 The key stays in the environment variable.",
                theme.attention,
            );
        }
        Step::Verifying => note(
            &mut lines,
            "verifying… loading a large model can take a while",
            theme.muted,
        ),
        Step::Confirm(report) => {
            note(&mut lines, &report.settings.describe(), theme.accent);
            for finding in &report.findings {
                note(&mut lines, &format!("· {finding}"), theme.muted);
            }
            let destination = if report.settings.is_local() {
                "Prompts stay on this machine."
            } else {
                "Prompts and files the agent reads are sent to that server."
            };
            note(&mut lines, destination, theme.attention);
            note(
                &mut lines,
                &format!("Workspace (read-only): {}", app.directory.display()),
                theme.base,
            );
            note(&mut lines, "[enter] confirm    [esc] back", theme.muted);
        }
        Step::Saving => note(&mut lines, "saving…", theme.muted),
    }
    lines
}
