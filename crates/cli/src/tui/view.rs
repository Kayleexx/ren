//! The workspace shell and its three views. Every daemon or model string is cleaned first.

use super::{
    app::{Anchor, App, Overlay, SLIDE, View, elapsed, unfinished},
    attention,
    avatar::{self, Mood},
    execution,
    layout::{centered, inset, introduction, readable, split},
    markdown::{self, Block as Part},
    memory, overlay, permissions, setup_view, sidebar, steps,
    tasks::described,
    tasks::label,
    theme::{Background, Figure, Theme, ends, fit, wrap},
};
use crate::output::clean;
use protocol::{
    AgentView, ModelSettings, Permission, Role, RunId, ServerKind, state::AgentState,
    state::RunState,
};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

/// From this width a conversation gets a side column.
const SIDEBAR_AT: u16 = 112;
const EXAMPLES: [&str; 3] = [
    "help me understand this codebase",
    "explain how this project works",
    "find interesting things in this folder",
];
const PLACEHOLDER: &str = "give your agent something to do";
const MAX_INPUT_LINES: usize = 5;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    frame.render_widget(Block::new().style(theme.base), frame.area());
    // Setup is a screen of its own: nothing of the workspace shows behind it.
    if let Some(Overlay::Setup(setup)) = &app.overlay {
        setup_view::draw(app, setup, theme, frame);
        return;
    }
    draw_workspace(app, theme, frame);
}

fn draw_workspace(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    let inner = inset(frame.area());
    let width = inner.width;
    let page = app.overlay.as_ref().filter(|o| !overlay::is_menu(o));

    let input = input_lines(app, theme, width);
    let composing = app.view == View::Work && page.is_none();
    // The composer gives up its frame, then its hints, before the input itself.
    let boxed = width >= 44 && inner.height >= 18;
    let airy = boxed && inner.height >= 28;
    let composer_height = match (composing, boxed, inner.height >= 9) {
        (false, ..) => 0,
        (true, true, _) => input.lines.len() as u16 + if airy { 6 } else { 4 },
        (true, false, true) => input.lines.len() as u16 + 2,
        (true, false, false) => input.lines.len() as u16 + 1,
    };
    let notice = notice(app, theme, width);
    let spaced = u16::from(inner.height >= 14);
    let [
        _,
        header,
        _,
        tabs,
        underline,
        body,
        status,
        composer,
        rule,
        footer,
    ] = Layout::vertical([
        Constraint::Length(u16::from(inner.height >= 22)),
        Constraint::Length(1),
        Constraint::Length(spaced),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(u16::from(notice.is_some())),
        Constraint::Length(composer_height),
        Constraint::Length(spaced),
        Constraint::Length(u16::from(inner.height >= 8)),
    ])
    .areas(inner);

    draw_header(app, theme, frame, header);
    draw_tabs(app, theme, frame, tabs, underline);
    let body = Rect::new(
        body.x,
        body.y + spaced,
        body.width,
        body.height.saturating_sub(spaced),
    );
    match page {
        Some(open) => overlay::page(app, open, theme, frame, body),
        None => match app.view {
            View::Work => draw_work(app, theme, frame, body),
            View::Team => draw_team(app, theme, frame, body),
            View::Memory => draw_memory(app, theme, frame, body),
        },
    }
    if let Some(notice) = notice {
        frame.render_widget(Paragraph::new(notice), status);
    }
    if composing {
        draw_composer(app, theme, frame, composer, &input, boxed);
    }
    if let Some(open) = app.overlay.as_ref().filter(|o| overlay::is_menu(o)) {
        // On a short terminal the menu needs the composer's rows too.
        let area = if body.height < 8 {
            Rect::new(body.x, body.y, body.width, composer.bottom() - body.y)
        } else {
            body
        };
        overlay::menu(app, open, theme, frame, area);
    }
    frame.render_widget(Paragraph::new(theme.rule(width)), rule);
    frame.render_widget(Paragraph::new(footer_line(app, theme, width)), footer);
}

fn draw_header(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let g = theme.glyphs;
    let (dot, label, style) = match &app.workspace {
        _ if app.offline => (g.offline, "offline", theme.error),
        None if app.exploring => (g.offline, "no model yet", theme.attention),
        None => (g.offline, "connecting", theme.muted),
        Some(w) => match &w.model {
            ModelSettings::Mock { .. } => (g.online, "mock (not a live model)", theme.attention),
            model if model.is_local() => (g.online, "local", theme.accent),
            ModelSettings::OpenaiCompatible { .. } => (g.online, "cloud", theme.attention),
        },
    };
    let right = vec![
        Span::styled(format!("{dot} "), style),
        Span::styled(label, theme.muted),
    ];
    let taken = 8 + label.len() + 4;
    let root = app
        .workspace
        .as_ref()
        .map_or_else(String::new, |w| theme.path(&w.root));
    let left = vec![
        Span::styled("ren.", theme.accent),
        Span::raw("  "),
        Span::styled(
            tail(
                &root,
                usize::from(area.width).saturating_sub(taken),
                g.ellipsis,
            ),
            theme.muted,
        ),
    ];
    frame.render_widget(Paragraph::new(ends(left, right, area.width)), area);
}

/// The end of a path says more than its beginning.
fn tail(path: &str, width: usize, ellipsis: &str) -> String {
    let length = path.chars().count();
    if length <= width {
        return path.to_owned();
    }
    let keep = width.saturating_sub(ellipsis.chars().count());
    let end: String = path.chars().skip(length - keep).collect();
    format!("{ellipsis}{end}")
}

fn draw_tabs(app: &App, theme: &Theme, frame: &mut Frame<'_>, tabs: Rect, underline: Rect) {
    const TABS: [(View, &str); 3] = [
        (View::Work, "work"),
        (View::Memory, "memory"),
        (View::Team, "team"),
    ];
    // Where a view's marker starts and how long it is.
    let place = |wanted: View| {
        let mut x = 0;
        for (view, name) in TABS {
            if view == wanted {
                return (x, name.len());
            }
            x += name.len() + 3;
        }
        (0, 4)
    };
    let mut names = Vec::new();
    for (view, name) in TABS {
        let style = if view == app.view {
            theme.accent
        } else {
            theme.muted
        };
        names.push(Span::styled(name, style));
        names.push(Span::raw("   "));
    }
    let (mut start, mut length) = place(app.view);
    if let Some((from, at)) = app.slid {
        let gone = app.pet.now.saturating_duration_since(at);
        if gone < SLIDE {
            let (old, old_length) = place(from);
            let part = gone.as_millis() as usize;
            let all = SLIDE.as_millis() as usize;
            start = (old * (all - part) + start * part) / all;
            length = (old_length * (all - part) + length * part) / all;
        }
    }
    let width = usize::from(underline.width);
    let line = Line::from(vec![
        Span::styled(theme.glyphs.rule.repeat(start), theme.border),
        Span::styled(theme.glyphs.underline.repeat(length), theme.accent),
        Span::styled(
            theme
                .glyphs
                .rule
                .repeat(width.saturating_sub(start + length)),
            theme.border,
        ),
    ]);
    let hint = vec![Span::styled("ctrl+k", theme.muted)];
    frame.render_widget(Paragraph::new(ends(names, hint, tabs.width)), tabs);
    frame.render_widget(Paragraph::new(line), underline);
}

fn notice(app: &App, theme: &Theme, width: u16) -> Option<Line<'static>> {
    let (text, style) = if app.offline {
        let sep = theme.glyphs.sep;
        let text = format!("showing last known state {sep} ctrl+r reconnects");
        (text, theme.error)
    } else if app.sending {
        (format!("saving{}", theme.glyphs.ellipsis), theme.muted)
    } else if let Some(headline) = app.attention.headline(theme.glyphs.sep) {
        (headline, theme.attention)
    } else if let Some(notice) = &app.notice {
        (notice.clone(), theme.attention)
    } else {
        // Only advice: the model changes when the user chooses one, never by itself.
        let sep = theme.glyphs.sep;
        let why = app.struggling()?;
        (
            format!("{why} {sep} /model: lighter model or provider"),
            theme.attention,
        )
    };
    let text = fit(&text, usize::from(width), theme.glyphs.ellipsis);
    Some(Line::styled(text, style))
}

fn provider(model: &ModelSettings) -> String {
    match model {
        ModelSettings::Mock { .. } => "mock".to_owned(),
        ModelSettings::OpenaiCompatible {
            server: ServerKind::Ollama,
            ..
        } => "ollama".to_owned(),
        ModelSettings::OpenaiCompatible {
            server: ServerKind::LmStudio,
            ..
        } => "lm studio".to_owned(),
        ModelSettings::OpenaiCompatible { endpoint, .. } => endpoint
            .url()
            .host_str()
            .unwrap_or("custom endpoint")
            .to_owned(),
    }
}

/// What is true now on the left, the keys that matter here on the right.
fn footer_line(app: &App, theme: &Theme, width: u16) -> Line<'static> {
    let g = theme.glyphs;
    let sep = g.sep;
    let count = app.agents.len();
    let plural = if count == 1 { "" } else { "s" };
    let left = match &app.workspace {
        // Team shows the model in the agent's profile.
        Some(_) if count > 0 && app.view == View::Team => format!("{count} agent{plural}"),
        Some(w) if count > 0 => {
            let busy = app
                .runs
                .iter()
                .filter(|r| r.parent.is_none() && super::app::unfinished(r.status))
                .count();
            let busy = if busy > 0 {
                format!(" {sep} {busy} working")
            } else {
                String::new()
            };
            format!("{count} agent{plural}{busy} {sep} {}", provider(&w.model))
        }
        None if app.exploring => format!("no model {sep} /model sets one up"),
        _ => String::new(),
    };
    let keys = match app.view {
        _ if matches!(app.overlay, Some(Overlay::Question)) => {
            format!("o allow once {sep} a always {sep} d deny {sep} esc later")
        }
        _ if app.overlay.is_some() => {
            format!("esc back {sep} ctrl+k actions {sep} ctrl+d detach")
        }
        View::Work if app.steps.focus.is_some() => {
            format!("up/down move {sep} enter open {sep} a all {sep} esc leave")
        }
        View::Work if app.active_run().is_some() && width >= SIDEBAR_AT => {
            format!("ctrl+o steps {sep} ctrl+t sidebar {sep} ctrl+c cancel {sep} ctrl+d detach")
        }
        View::Work if app.active_run().is_some() => {
            format!("ctrl+c cancel {sep} ctrl+d detach")
        }
        View::Work if width >= SIDEBAR_AT && !app.conversation.is_empty() => {
            format!("ctrl+o steps {sep} ctrl+t sidebar {sep} ? help {sep} ctrl+d detach")
        }
        View::Work => format!("? help {sep} ctrl+d detach"),
        View::Memory => format!("{} {sep} ? help", app.memory.keys(sep)),
        View::Team if split(inset(Rect::new(0, 0, width, u16::MAX))).is_some() => {
            format!("+ new {sep} ? help {sep} ctrl+d detach")
        }
        View::Team => team_keys(app, sep),
    };
    let used = left.chars().count() + keys.chars().count();
    let left = if used < usize::from(width) {
        left
    } else {
        String::new()
    };
    if left.is_empty() {
        return Line::styled(fit(&keys, usize::from(width), g.ellipsis), theme.muted);
    }
    ends(
        vec![Span::styled(left, theme.muted)],
        vec![Span::styled(keys, theme.muted)],
        width,
    )
}

/// What the keys do for the chosen row.
fn team_keys(app: &App, sep: &str) -> String {
    match app.agents.get(app.team_index) {
        Some(agent) if app.current_run(&agent.name).is_some() => {
            format!("enter inspect {sep} s stop {sep} t tasks {sep} m memory {sep} p permissions")
        }
        Some(_) => {
            format!("enter talk {sep} t tasks {sep} m memory {sep} p permissions {sep} + new")
        }
        None => format!("enter create {sep} ctrl+k actions"),
    }
}

/// The chosen agent's unfinished task and who is helping with it.
fn now(app: &App, theme: &Theme, width: u16) -> Vec<Line<'static>> {
    let Some(agent) = app.agents.get(app.team_index) else {
        return Vec::new();
    };
    let Some(run) = app.current_run(&agent.name) else {
        return Vec::new();
    };
    let room = usize::from(width);
    let ellipsis = theme.glyphs.ellipsis;
    let mut lines = vec![
        Line::styled("NOW", theme.muted),
        Line::raw(fit(&run.input, room, ellipsis)),
        Line::styled(
            fit(
                run.waiting.as_deref().unwrap_or(label(run.status)),
                room,
                ellipsis,
            ),
            theme.attention,
        ),
    ];
    lines.extend(attention::tree(app, theme, run.id, room));
    lines
}

struct Input {
    lines: Vec<Line<'static>>,
    cursor: (u16, u16),
}

fn attached(app: &App, theme: &Theme, room: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    app.preview
        .1
        .iter()
        .map(|file| {
            let range = match (file.from, file.to) {
                (Some(from), Some(to)) if from != to => format!(" lines {from}-{to}"),
                (Some(from), _) => format!(" line {from}"),
                _ => String::new(),
            };
            let (text, style) = match &file.problem {
                Some(problem) => (format!("@{}: {problem}", file.path), theme.attention),
                None => (
                    format!(
                        "attaches {}{range} {} {} line(s), {:.1} KB",
                        file.path,
                        g.sep,
                        file.lines,
                        file.bytes as f64 / 1024.0
                    ),
                    theme.muted,
                ),
            };
            Line::styled(fit(&text, room, g.ellipsis), style)
        })
        .collect()
}

fn input_lines(app: &App, theme: &Theme, width: u16) -> Input {
    let g = theme.glyphs;
    let room = usize::from(width).saturating_sub(6);
    let mut lines = attached(app, theme, room);
    let above = lines.len() as u16;
    if app.composer.is_empty() {
        let hint = format!("{PLACEHOLDER}{}", g.ellipsis);
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.muted),
            Span::styled(fit(&hint, room, g.ellipsis), theme.muted),
        ]));
        return Input {
            lines,
            cursor: (above, 0),
        };
    }
    let (rows, row, column) = app.composer.rows(room);
    let skip = (row + 1).saturating_sub(MAX_INPUT_LINES);
    let selection = app.composer.selection().unwrap_or_default();
    for (number, range) in rows.iter().enumerate().skip(skip).take(MAX_INPUT_LINES) {
        let mark = if number == 0 { g.pointer } else { " " };
        let start = selection.start.clamp(range.start, range.end);
        let end = selection.end.clamp(range.start, range.end);
        let part = |a: usize, b: usize| clean(&app.composer[a..b]);
        lines.push(Line::from(vec![
            Span::styled(format!("{mark} "), theme.muted),
            Span::raw(part(range.start, start)),
            Span::styled(part(start, end), theme.selected),
            Span::raw(part(end, range.end)),
        ]));
    }
    Input {
        lines,
        cursor: (above + (row - skip) as u16, column as u16),
    }
}

fn draw_composer(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    input: &Input,
    boxed: bool,
) {
    let inner = if boxed {
        theme.panel(frame, area, theme.surface)
    } else {
        area
    };
    let g = theme.glyphs;
    let mut who = Vec::new();
    if let Some(face) = app.face(theme, &app.selected) {
        who.extend([face, Span::raw(" ")]);
    }
    who.push(Span::styled(format!("@{}", app.selected), theme.accent));
    let about = match &app.workspace {
        Some(w) if inner.width >= 60 => {
            let place = if w.model.is_local() {
                "local"
            } else {
                "hosted"
            };
            format!(
                "{} {} {place} {} read-only",
                model_name(&w.model),
                g.sep,
                g.sep
            )
        }
        _ => "read-only".to_owned(),
    };
    let about = fit(
        &about,
        usize::from(inner.width).saturating_sub(20),
        g.ellipsis,
    );
    let mut lines = vec![ends(
        who,
        vec![Span::styled(about, theme.muted)],
        inner.width,
    )];
    lines.extend(input.lines.iter().cloned());
    let airy = boxed && usize::from(inner.height) >= input.lines.len() + 4;
    if airy {
        lines.insert(1, Line::default());
        lines.push(Line::default());
    }
    if usize::from(inner.height) > lines.len() {
        let sep = g.sep;
        let keys = if app.composer.is_empty() {
            format!("@ agents, files {sep} / actions")
        } else {
            format!("alt+enter new line {sep} ctrl+e editor {sep} ctrl+p previous")
        };
        let keys = fit(
            &keys,
            usize::from(inner.width).saturating_sub(10),
            g.ellipsis,
        );
        lines.push(ends(
            vec![Span::styled(keys, theme.muted)],
            vec![Span::styled(format!("enter {}", g.enter), theme.accent)],
            inner.width,
        ));
    }
    if app.overlay.is_none() {
        let (row, column) = input.cursor;
        let x = inner.x + (2 + column).min(inner.width.saturating_sub(1));
        let y = inner.y + (1 + row + u16::from(airy)).min(inner.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// What the empty Work view says first.
fn greeting(app: &App, theme: &Theme) -> (&'static str, String) {
    let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
    let (title, subtitle) = if app.exploring {
        (
            "have a look around.",
            "No model yet. /model sets one up.".to_owned(),
        )
    } else if app.runs.is_empty() {
        let ready = if app.agents.len() > 1 {
            "Your agents are ready."
        } else {
            "Your first agent is ready."
        };
        ("what are we working on?", ready.to_owned())
    } else if working == 0 {
        ("hey, you're back.", "Nothing is running.".to_owned())
    } else {
        let subtitle = format!("{working} working {} progress saved", theme.glyphs.sep);
        ("hey, you're back.", subtitle)
    };
    (title, app.pet.says().map_or(subtitle, str::to_owned))
}

/// Recent work, or things to try when there is none.
fn suggestions(app: &App, theme: &Theme, width: u16, limit: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let room = usize::from(width);
    if app.runs.is_empty() {
        let mut lines = vec![Line::styled("A FEW THINGS TO TRY", theme.muted)];
        lines.extend(EXAMPLES.iter().map(|example| {
            Line::from(vec![
                Span::styled(format!("{} ", g.bullet), theme.accent),
                Span::raw(fit(example, room.saturating_sub(2), g.ellipsis)),
            ])
        }));
        return lines;
    }
    let mut lines = attention::away(app, theme, room, limit.min(5), None);
    if !lines.is_empty() {
        lines.push(Line::default());
    }
    lines.push(Line::styled("RECENT", theme.muted));
    let recent = app.runs.iter().filter(|r| r.parent.is_none());
    lines.extend(recent.take(limit).map(|run| {
        let (mark, style) = match run.status {
            RunState::Completed => (g.done, theme.accent),
            RunState::Failed | RunState::Cancelled => ("!", theme.attention),
            RunState::Queued | RunState::Running | RunState::Waiting => (g.online, theme.accent),
        };
        let who = format!("@{} {} {}", run.agent, g.sep, label(run.status));
        let space = room.saturating_sub(who.chars().count() + 4);
        ends(
            vec![
                Span::styled(format!("{mark} "), style),
                Span::raw(fit(&run.input, space, g.ellipsis)),
            ],
            vec![Span::styled(who, theme.muted)],
            width,
        )
    }));
    lines
}

fn draw_welcome(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let (title, subtitle) = greeting(app, theme);
    let figure = app.prefs.mascot.then(|| companion(app));
    let limit = usize::from(area.height).saturating_sub(2).clamp(3, 12);
    if let Some((side, main)) = split(area) {
        introduction(theme, frame, side, figure, title, &subtitle);
        let main = readable(main);
        centered(frame, main, suggestions(app, theme, main.width, limit));
        return;
    }
    // The mascot is the first thing to give way when space is short.
    let width = if area.height >= 10 && figure.is_some() {
        area.width
    } else {
        0
    };
    let figure = figure.unwrap_or(Figure::Ren(Default::default()));
    let mut lines = theme.hero(figure, title, &subtitle, width);
    // The hero drops the creature when the words would not fit beside it.
    let seated = lines.len() > 2;
    lines.push(Line::default());
    lines.extend(suggestions(app, theme, area.width, limit.min(6)));
    let top = centered(frame, area, lines);
    if seated {
        theme.seat(Rect::new(area.x, area.y + top, CAT, 5), area);
    }
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

// `main` is Ren itself; any other agent brings its own creature.
fn companion(app: &App) -> Figure {
    let other = app
        .agents
        .iter()
        .find(|a| a.name == app.selected && !a.name.is_main());
    match other {
        Some(agent) => {
            let mood = app.mood(agent);
            Figure::Agent {
                avatar: agent.avatar,
                mood,
                clock: app.avatar_clock(mood),
                changed: app.mood_began(&agent.name),
                greeted: app.greeted,
            }
        }
        None => Figure::Ren(app.pet.frame(app.pet_facts()).0),
    }
}

/// Company during a conversation, with whatever it has to say.
pub(super) fn company(app: &App, theme: &Theme, inline: bool) -> Vec<Line<'static>> {
    let facts = app.pet_facts();
    let mut cat = theme.figure(companion(app), false);
    let slow = facts.slow.then(|| {
        if app.workspace.as_ref().is_some_and(|w| w.model.is_local()) {
            "the gpu is having a moment."
        } else {
            "still thinking out there."
        }
    });
    let hint = app.pet.unmet().then_some("ctrl+g says hi");
    if let Some(said) = app.pet.says().or(slow).or(hint) {
        if inline {
            cat[2].spans.push(Span::raw("   "));
            cat[2]
                .spans
                .push(Span::styled(said.to_owned(), theme.muted));
        } else {
            cat.push(Line::styled(said.to_owned(), theme.muted));
        }
    }
    cat
}

fn draw_work(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    if app.conversation.is_empty() {
        draw_welcome(app, theme, frame, area);
        return;
    }
    let g = theme.glyphs;
    app.wide.set(area.width >= SIDEBAR_AT);
    let area = if area.width >= SIDEBAR_AT {
        let side = if app.prefs.rail {
            sidebar::WIDTH
        } else {
            sidebar::STRIP
        };
        let [rail, rule, talk] = Layout::horizontal([
            Constraint::Length(side),
            Constraint::Length(3),
            Constraint::Min(0),
        ])
        .areas(area);
        sidebar::draw(app, theme, frame, rail);
        let bar = if theme.unicode { "│" } else { "|" };
        let column = vec![Line::styled(format!(" {bar}"), theme.border); usize::from(rule.height)];
        frame.render_widget(Paragraph::new(column), rule);
        talk
    } else if area.height >= 14 && app.prefs.mascot {
        let [talk, below] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(5)]).areas(area);
        frame.render_widget(Paragraph::new(company(app, theme, true)), below);
        theme.seat(Rect::new(below.x, below.y, CAT, 5), below);
        talk
    } else {
        area
    };
    let area = if let Some(strip) = sidebar::swarm(app, theme, usize::from(area.width)) {
        let [top, rest] = Layout::vertical([Constraint::Length(1), Constraint::Min(0)]).areas(area);
        frame.render_widget(Paragraph::new(strip), top);
        rest
    } else {
        area
    };
    let area = readable(area);
    let width = usize::from(area.width);
    let mut transcript = Transcript::default();
    let push = |lines: &mut Vec<Line<'static>>, text: &str, prefix: &str, style: Style| {
        let indent = prefix.chars().count();
        for (number, part) in wrap(text, width.saturating_sub(indent))
            .into_iter()
            .enumerate()
        {
            let lead = if number == 0 {
                prefix.to_owned()
            } else {
                " ".repeat(indent)
            };
            lines.push(Line::from(vec![
                Span::styled(lead, theme.muted),
                Span::styled(part, style),
            ]));
        }
    };
    let mut walk = steps::Walk::default();
    let mut labelled: Option<RunId> = None;
    for (position, message) in app.conversation.iter().enumerate() {
        let mut lines = Vec::new();
        transcript.begin(message.run);
        match message.role {
            Role::User => {
                if position > 0 {
                    push(&mut lines, "", "", Style::new());
                }
                lines.extend(user_block(theme, &message.content, width));
            }
            Role::Assistant => {
                if labelled != Some(message.run) {
                    labelled = Some(message.run);
                    let who = app
                        .runs
                        .iter()
                        .find(|r| r.id == message.run)
                        .map_or_else(|| app.selected.to_string(), |r| r.agent.to_string());
                    lines.push(Line::default());
                    lines.push(Line::styled(who, theme.accent));
                }
                steps::lines(
                    app,
                    theme,
                    &message.tools,
                    width,
                    &mut walk,
                    transcript.height,
                    &mut lines,
                );
                if !message.content.is_empty() {
                    transcript.text(&mut lines);
                    let inner = width.saturating_sub(2);
                    transcript.parts(markdown::render(theme, &message.content, inner, app.raw));
                }
            }
            Role::System | Role::Tool => {}
        }
        let next = app.conversation.get(position + 1);
        if next.is_some_and(|next| next.run == message.run) {
            transcript.text(&mut lines);
            continue;
        }
        let live = app.live.get(&message.run);
        let run = app.runs.iter().find(|r| r.id == message.run);
        // What the daemon recorded, unless this client has heard something newer.
        let waiting = live
            .and_then(|l| l.waiting.as_deref())
            .or_else(|| run.and_then(|r| r.waiting.as_deref()));
        let took = app
            .runs
            .iter()
            .find(|r| r.id == message.run)
            .map(|r| duration(elapsed(r.created_at)));
        let clock = took.map_or_else(String::new, |t| format!(" {} {t}", g.sep));
        match message.run_status {
            RunState::Failed => {
                let reason = app
                    .runs
                    .iter()
                    .find(|r| r.id == message.run)
                    .and_then(|r| r.error.as_deref())
                    .unwrap_or("task failed");
                push(&mut lines, reason, "  ! ", theme.error);
            }
            RunState::Cancelled => push(&mut lines, "cancelled", "  ! ", theme.attention),
            RunState::Queued => {
                let status = format!("{}{clock}", waiting.unwrap_or("queued"));
                push(&mut lines, &status, "  ", theme.muted);
            }
            RunState::Running | RunState::Waiting => {
                if let Some(earlier) = live.map(|l| l.earlier).filter(|n| *n > 0) {
                    let said = format!("{} {earlier} earlier step(s)", g.ellipsis);
                    push(&mut lines, &said, "  ", theme.muted);
                }
                for activity in live.iter().flat_map(|l| l.activity.iter()) {
                    let activity = match activity.split_once(' ') {
                        Some((mark @ ("✓" | "✗"), call)) => {
                            format!("{mark} {}", described(call))
                        }
                        _ => activity.clone(),
                    };
                    push(&mut lines, &activity, "  ", theme.muted);
                }
                if let Some(draft) = live.map(|l| &l.draft).filter(|d| !d.is_empty()) {
                    push(&mut lines, "draft, not yet accepted", "  ", theme.attention);
                    transcript.text(&mut lines);
                    let inner = width.saturating_sub(2);
                    transcript.parts(markdown::render(theme, draft, inner, app.raw));
                }
                let doing = match live {
                    Some(l) if !l.draft.is_empty() => "writing",
                    Some(l) if l.answered => "working",
                    _ => "waiting for the model",
                };
                let status = format!("{}{clock}", waiting.unwrap_or(doing));
                push(&mut lines, &status, "  ", theme.muted);
            }
            RunState::Completed => {
                if let Some((run, took, at)) = app.finished
                    && run == message.run
                {
                    // Bright for a moment, then it settles.
                    let fresh = app.pet.now.saturating_duration_since(at).as_secs() < 2;
                    let style = if fresh { theme.accent } else { theme.muted };
                    let done = format!("done {} {}", g.sep, duration(took.as_secs()));
                    push(&mut lines, &done, &format!("  {} ", g.done), style);
                }
            }
        }
        lines.extend(attention::tree(app, theme, message.run, width));
        if let Some(inspected) = app
            .inspected
            .as_ref()
            .filter(|i| i.report.run.id == message.run)
        {
            lines.extend(execution::card(theme, &inspected.report, width));
        }
        transcript.text(&mut lines);
    }
    app.steps.groups.set(walk.ordinal);
    transcript.focus = walk.focus_line;
    transcript.draw(app, frame, area);
}

fn user_block(theme: &Theme, text: &str, width: usize) -> Vec<Line<'static>> {
    let bar = if theme.unicode { "▎" } else { "|" };
    let inner = width.saturating_sub(3).max(1);
    wrap(text, inner)
        .into_iter()
        .map(|part| {
            let pad = inner.saturating_sub(part.chars().count());
            Line::from(vec![
                Span::styled(format!("{bar} "), theme.accent.patch(theme.surface)),
                Span::styled(part, theme.strong.patch(theme.surface)),
                Span::styled(" ".repeat(pad + 1), theme.surface),
            ])
        })
        .collect()
}

enum Chunk {
    Own(Vec<Line<'static>>),
    Rendered(Part),
}

impl Chunk {
    fn len(&self) -> usize {
        match self {
            Self::Own(lines) => lines.len(),
            Self::Rendered(part) => part.len,
        }
    }
}

// Only the lines on screen are copied out; cached answers are shared, not rebuilt.
#[derive(Default)]
struct Transcript {
    chunks: Vec<Chunk>,
    /// Each message's run, its position within that run and its first line.
    starts: Vec<(RunId, usize, usize)>,
    height: usize,
    focus: Option<(usize, usize)>,
}

impl Transcript {
    fn begin(&mut self, run: RunId) {
        let nth = self.starts.iter().filter(|s| s.0 == run).count();
        self.starts.push((run, nth, self.height));
    }

    fn push(&mut self, chunk: Chunk) {
        self.height += chunk.len();
        self.chunks.push(chunk);
    }

    fn text(&mut self, lines: &mut Vec<Line<'static>>) {
        if !lines.is_empty() {
            self.push(Chunk::Own(std::mem::take(lines)));
        }
    }

    fn parts(&mut self, parts: Vec<Part>) {
        for part in parts {
            self.push(Chunk::Rendered(part));
        }
    }

    // The line to show first: the newest page, or where the reader's anchor now falls.
    fn top(&self, app: &App, rows: usize, width: u16) -> usize {
        let bottom = self.height.saturating_sub(rows);
        let anchored = app.reading.anchor.get().and_then(|anchor| {
            let at = self
                .starts
                .iter()
                .position(|s| s.0 == anchor.run && s.1 == anchor.nth)?;
            let start = self.starts[at].2;
            let end = self.starts.get(at + 1).map_or(self.height, |s| s.2);
            // Text only grows at its end, so lines move only when the width changes.
            let line = if width == anchor.width {
                anchor.line
            } else {
                anchor.line * (end - start) / anchor.height.max(1)
            };
            Some(start + line)
        });
        let moved = app.reading.pending.replace(0);
        let top = anchored
            .unwrap_or(bottom)
            .saturating_add_signed(-moved)
            .min(bottom);
        let top = match self.focus {
            Some((line, _)) if line < top => line,
            Some((line, len)) if line + len > top + rows => {
                (line + len).saturating_sub(rows).min(line)
            }
            _ => top,
        };
        // Scrolling to the end follows again; a message that merely grew does not.
        let follow = top >= bottom && (anchored.is_none() || moved < 0);
        let anchor = (!follow && self.height > rows).then(|| {
            let at = self.starts.iter().rposition(|s| s.2 <= top)?;
            let (run, nth, start) = self.starts[at];
            let end = self.starts.get(at + 1).map_or(self.height, |s| s.2);
            Some(Anchor {
                run,
                nth,
                line: top - start,
                height: end - start,
                width,
            })
        });
        app.reading.anchor.set(anchor.flatten());
        top
    }

    fn draw(&self, app: &App, frame: &mut Frame<'_>, area: Rect) {
        let rows = usize::from(area.height);
        let top = self.top(app, rows, area.width);
        let mut visible: Vec<Line<'static>> = Vec::with_capacity(rows);
        let mut start = 0;
        for chunk in &self.chunks {
            let end = start + chunk.len();
            if end > top {
                let from = top.saturating_sub(start);
                let take = rows - visible.len();
                match chunk {
                    Chunk::Own(lines) => {
                        visible.extend(lines.iter().skip(from).take(take).cloned());
                    }
                    Chunk::Rendered(part) => {
                        let lines = part.lines[..part.len].iter().skip(from).take(take);
                        visible.extend(lines.map(|line| {
                            let mut spans = vec![Span::raw("  ")];
                            spans.extend(line.spans.iter().cloned());
                            Line::from(spans).style(line.style)
                        }));
                    }
                }
            }
            if visible.len() >= rows {
                break;
            }
            start = end;
        }
        frame.render_widget(Paragraph::new(visible), area);
    }
}

pub(super) fn status(app: &App, theme: &Theme, agent: &AgentView) -> (&'static str, Style) {
    if app
        .attention
        .approvals()
        .iter()
        .any(|a| a.agent == agent.name)
    {
        return ("needs you", theme.attention);
    }
    match (app.current_run(&agent.name), app.mood(agent)) {
        _ if agent.status == AgentState::Disabled => ("disabled", theme.muted),
        (Some(run), _) => (label(run.status), theme.accent),
        (None, Mood::Failed) => ("last task failed", theme.error),
        (None, Mood::Done) => ("just finished", theme.accent),
        (None, Mood::Sleeping) => ("resting", theme.muted),
        (None, _) => ("ready", theme.muted),
    }
}

// One agent in the list: its creature beside name, state and purpose.
fn entry(
    app: &App,
    theme: &Theme,
    agent: &AgentView,
    chosen: bool,
    pictured: bool,
    width: u16,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let taken = if pictured { avatar::SMALL_WIDTH + 3 } else { 0 };
    let room = usize::from(width).saturating_sub(taken + 2);
    let (state, style) = status(app, theme, agent);
    let mark = if chosen { g.pointer } else { " " };
    let name = Span::styled(
        fit(&format!("@{}", agent.name), room, g.ellipsis),
        if chosen { theme.accent } else { theme.strong },
    );
    let tint = |lines: &mut [Line<'static>]| {
        for line in lines.iter_mut().filter(|_| chosen) {
            let spare = (room + 2).saturating_sub(line.width());
            line.spans.push(Span::raw(" ".repeat(spare)));
            for span in &mut line.spans {
                span.style = span.style.bg_of(theme.selected);
            }
        }
    };
    let mut text = vec![
        Line::from(vec![Span::styled(format!("{mark} "), theme.accent), name]),
        Line::from(vec![Span::raw("  "), Span::styled(state, style)]),
        Line::from(vec![
            Span::raw("  "),
            Span::styled(fit(&agent.purpose, room, g.ellipsis), theme.muted),
        ]),
    ];
    if !pictured {
        if let Some(face) = app.face(theme, &agent.name) {
            text[0].spans.splice(1..1, [face, Span::raw(" ")]);
        }
        text.pop();
        tint(&mut text);
        text.push(Line::default());
        return text;
    }
    tint(&mut text);
    // Level with the middle of the creature.
    text.insert(0, Line::default());
    text.push(Line::default());
    let portrait = theme.portrait(
        agent.avatar,
        app.mood(agent),
        app.avatar_clock(app.mood(agent)),
        app.mood_began(&agent.name),
        None,
        false,
    );
    portrait
        .into_iter()
        .zip(text)
        .map(|(mut picture, words)| {
            picture.spans.push(Span::raw(" "));
            picture.spans.extend(words.spans);
            picture
        })
        .collect()
}

fn draw_team(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let parts = split(area);
    let (list, detail) = match parts {
        Some((side, main)) => (side, Some(main)),
        None => (area, None),
    };
    let mut lines = vec![Line::styled("YOUR AGENTS", theme.muted), Line::default()];
    let rows = usize::from(list.height.saturating_sub(3));
    // A clear row between creatures, so a hop never touches its neighbour.
    let fitting = rows / (avatar::SMALL_ROWS + 1);
    let pictured =
        app.prefs.mascot && list.width >= 34 && (fitting >= 3 || app.agents.len() < fitting);
    let each = if pictured { avatar::SMALL_ROWS + 1 } else { 3 };
    let range = super::theme::window(app.team_index, app.agents.len() + 1, rows / each);
    for index in range {
        let chosen = index == app.team_index;
        match app.agents.get(index) {
            Some(agent) => {
                lines.extend(entry(app, theme, agent, chosen, pictured, list.width));
                if pictured {
                    lines.push(Line::default());
                }
            }
            None => {
                let (mark, style) = if chosen {
                    (theme.glyphs.pointer, theme.accent)
                } else {
                    (" ", theme.muted)
                };
                let style = if chosen {
                    style.bg_of(theme.selected)
                } else {
                    style
                };
                lines.push(Line::styled(format!("{mark} + new agent "), style));
            }
        }
    }
    if app.exploring {
        lines.push(Line::styled(
            fit(
                "main is created when you choose a model.",
                usize::from(list.width),
                theme.glyphs.ellipsis,
            ),
            theme.attention,
        ));
    }
    // Without a side column the current task goes under the list.
    if detail.is_none() {
        lines.extend(now(app, theme, list.width));
    }
    frame.render_widget(Paragraph::new(lines), list);
    if let Some(detail) = detail {
        draw_agent(app, theme, frame, readable(detail));
    }
}

// What the agent may do, grouped by rule, from the daemon's answer.
fn access(app: &App, theme: &Theme, agent: &AgentView, width: usize) -> Vec<Line<'static>> {
    let rules = app
        .profile
        .as_ref()
        .filter(|(shown, _)| *shown == agent.name)
        .and_then(|(_, rules)| rules.as_ref());
    let Some(rules) = rules else {
        return field(theme, "access", "asking the daemon", width);
    };
    let mut lines = Vec::new();
    for (permission, name, style) in [
        (Permission::Allow, "allows", theme.accent),
        (Permission::Ask, "asks", theme.attention),
        (Permission::Deny, "denies", theme.error),
    ] {
        let tools: Vec<&str> = rules
            .iter()
            .filter(|rule| rule.permission == permission)
            .map(|rule| permissions::explained(&rule.tool).0)
            .collect();
        if tools.is_empty() {
            continue;
        }
        // Wraps between tools, so no description is split across rows.
        let room = width.saturating_sub(LABEL);
        let mut rows = vec![String::new()];
        for (at, tool) in tools.iter().enumerate() {
            let comma = if at + 1 < tools.len() { "," } else { "" };
            for word in wrap(&format!("{}{comma}", tool.to_lowercase()), room) {
                match rows.last_mut() {
                    Some(row) if row.is_empty() => row.push_str(&word),
                    Some(row) if Span::raw(format!("{row} {word}")).width() <= room => {
                        row.push(' ');
                        row.push_str(&word);
                    }
                    _ => rows.push(word),
                }
            }
        }
        lines.extend(labelled(name, style, rows));
    }
    lines
}

const LABEL: usize = 9;
pub(super) const CAT: u16 = super::pet::WIDTH as u16;

fn field(theme: &Theme, name: &str, value: &str, width: usize) -> Vec<Line<'static>> {
    let rows = wrap(value, width.saturating_sub(LABEL));
    labelled(name, theme.muted, rows)
}

fn labelled(name: &str, style: Style, rows: Vec<String>) -> Vec<Line<'static>> {
    rows.into_iter()
        .enumerate()
        .map(|(number, part)| {
            let name = if number == 0 { name } else { "" };
            Line::from(vec![
                Span::styled(format!("{name:<LABEL$}"), style),
                Span::raw(part),
            ])
        })
        .collect()
}

// The model by name; a hosted one also says where requests go.
pub(super) fn model_name(model: &ModelSettings) -> String {
    match model {
        ModelSettings::OpenaiCompatible { name, .. } if model.is_local() => {
            name.as_str().to_owned()
        }
        ModelSettings::OpenaiCompatible { name, .. } => {
            format!("{} at {}", name.as_str(), provider(model))
        }
        ModelSettings::Mock { .. } => model.describe(),
    }
}

/// The chosen agent in full: who it is, what it may do and what it has done.
fn draw_agent(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let Some(agent) = app.agents.get(app.team_index) else {
        return;
    };
    let width = usize::from(area.width);
    let g = theme.glyphs;
    let pictured = app.prefs.mascot && area.height >= 22 && width >= 48;
    let beside = if pictured {
        width.saturating_sub(avatar::LARGE_WIDTH + 5)
    } else {
        width
    };
    let (state, style) = status(app, theme, agent);
    let mut about = vec![
        Line::styled(format!("@{}", agent.name), theme.accent),
        Line::styled(state, style),
        Line::default(),
    ];
    about.extend(
        wrap(&agent.purpose, beside)
            .into_iter()
            .take(3)
            .map(Line::from),
    );
    let mut lines = if pictured {
        let mut portrait = theme.portrait(
            agent.avatar,
            app.mood(agent),
            app.avatar_clock(app.mood(agent)),
            app.mood_began(&agent.name),
            app.greeted,
            true,
        );
        for (row, words) in portrait.iter_mut().skip(2).zip(about) {
            row.spans.push(Span::raw("   "));
            row.spans.extend(words.spans.into_iter().map(|s| Span {
                style: words.style.patch(s.style),
                ..s
            }));
        }
        portrait
    } else {
        about
    };
    lines.push(Line::default());
    if let Some(workspace) = &app.workspace {
        let model = if app.model_details {
            workspace.model.describe()
        } else {
            model_name(&workspace.model)
        };
        lines.extend(field(theme, "model", &model, width));
        lines.push(Line::default());
    }
    lines.extend(access(app, theme, agent, width));
    lines.push(Line::default());
    let work = now(app, theme, area.width);
    let busy = !work.is_empty();
    if busy {
        lines.extend(work);
        lines.push(Line::default());
    }
    // The actions keep the last row; recent tasks take what is left above it.
    let room = usize::from(area.height).saturating_sub(lines.len() + 3);
    let own = app
        .runs
        .iter()
        .filter(|r| r.agent == agent.name && !unfinished(r.status));
    let recent: Vec<Line<'static>> = own
        .take(room.min(5))
        .map(|run| {
            let state = label(run.status);
            let space = width.saturating_sub(state.len() + 2);
            ends(
                vec![Span::raw(fit(&run.input, space, g.ellipsis))],
                vec![Span::styled(state, theme.muted)],
                area.width,
            )
        })
        .collect();
    if !recent.is_empty() {
        lines.push(Line::styled("RECENT", theme.muted));
        lines.extend(recent);
        lines.push(Line::default());
    }
    lines.push(Line::styled(
        fit(
            &format!("{} {} d model", team_keys(app, g.sep), g.sep),
            width,
            g.ellipsis,
        ),
        theme.muted,
    ));
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_memory(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let pose = app
        .prefs
        .mascot
        .then(|| Figure::Ren(app.pet.frame(app.pet_facts()).0));
    let empty = app
        .memory
        .loaded
        .as_ref()
        .is_some_and(|l| l.notes.is_empty() && l.changes.is_empty() && l.query.is_empty());
    let busy = app.memory.open.is_some() || app.memory.typing.is_some();
    let main = match split(area).filter(|_| empty && !busy) {
        Some((side, main)) => {
            introduction(
                theme,
                frame,
                side,
                pose,
                "memory",
                "What agents remember, and why.",
            );
            readable(main)
        }
        None => area,
    };
    memory::draw(&app.memory, theme, frame, main, elapsed);
}
