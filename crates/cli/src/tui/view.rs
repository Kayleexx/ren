use super::{
    app::{Anchor, App, Click, Overlay, SLIDE, View, elapsed},
    attention,
    avatar::Mood,
    execution, inline,
    intent::Intent,
    layout::inset,
    lounge,
    markdown::{self, Block as Part},
    memory_view, overlay, runs, setup_view, sidebar, steps, suggest,
    tasks::described,
    tasks::label,
    team,
    theme::{Figure, Theme, ends, fit, wrap},
    welcome,
};
use crate::output::clean;
use protocol::{
    AgentName, AgentView, ModelSettings, Role, RunId, ServerKind, state::AgentState,
    state::RunState,
};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

pub(super) const SIDEBAR_AT: u16 = 106;
pub(super) const ASIDE_AT: u16 = 164;
const ASIDE: u16 = 34;
const COLUMN: u16 = 118;
const PLACEHOLDER: &str = "Message";
const MAX_INPUT_LINES: usize = 5;
pub(super) const CAT: u16 = super::pet::WIDTH as u16;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    frame.render_widget(Block::new().style(theme.base), frame.area());
    // Setup is a screen of its own: nothing of the workspace shows behind it.
    if let Some(Overlay::Setup(setup)) = &app.overlay {
        setup_view::draw(app, setup, theme, frame);
    } else {
        draw_workspace(app, theme, frame);
    }
    if !theme.unicode {
        for cell in &mut frame.buffer_mut().content {
            if let Some(plain) = plain(cell.symbol()) {
                cell.set_symbol(plain);
            }
        }
    }
}

fn plain(symbol: &str) -> Option<&'static str> {
    Some(match symbol {
        "·" => "-",
        "…" => "~",
        "↑" | "▴" => "^",
        "↓" | "▾" => "v",
        "→" | "▸" | "›" | "❯" | "»" => ">",
        "←" | "‹" => "<",
        "↩" | "⏎" => "<",
        "“" | "”" => "\"",
        "’" | "‘" => "'",
        "✓" => "+",
        "✗" | "×" => "x",
        "●" | "◆" | "■" => "*",
        "○" | "◇" | "□" => "o",
        "▲" => "!",
        "│" | "┤" | "├" | "▎" | "▌" | "█" => "|",
        "─" | "━" | "└" | "┘" | "┌" | "┐" | "╰" | "╭" | "╮" | "╯" => "-",
        _ => return None,
    })
}

fn draw_workspace(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    let inner = inset(frame.area());
    let width = inner.width;
    let page = app.overlay.as_ref().filter(|o| !overlay::is_menu(o));
    let in_runs = matches!(page, Some(Overlay::Task(_) | Overlay::History { .. }));
    let composing = app.view == View::Work && page.is_none();
    let notice = notice(app, theme, width);
    let [_, header, underline, body, status, rule, footer] = Layout::vertical([
        Constraint::Length(u16::from(inner.height >= 28)),
        Constraint::Length(1),
        Constraint::Length(u16::from(inner.height >= 7)),
        Constraint::Min(0),
        Constraint::Length(u16::from(notice.is_some() && !composing)),
        Constraint::Length(u16::from(inner.height >= 14)),
        Constraint::Length(u16::from(inner.height >= 8)),
    ])
    .areas(inner);

    let shown = match (in_runs, app.view) {
        (true, _) => View::Runs,
        (_, View::Team) => View::Work,
        (_, view) => view,
    };
    let joints = match page {
        _ if in_runs => runs::draw(app, theme, frame, body),
        Some(open) => {
            let body = pad_top(body);
            overlay::page(app, open, theme, frame, body);
            Vec::new()
        }
        None => match app.view {
            View::Work => draw_work(app, theme, frame, body, notice.clone()),
            View::Team => {
                team::draw(app, theme, frame, pad_top(body));
                Vec::new()
            }
            View::Memory => memory_view::draw(app, theme, frame, body),
            View::Runs => runs::draw(app, theme, frame, body),
        },
    };
    draw_header(app, theme, frame, header, shown);
    draw_underline(app, theme, frame, underline, shown, &joints);
    if let Some(notice) = notice {
        frame.render_widget(Paragraph::new(notice), status);
    }
    if let Some(open) = app.overlay.as_ref().filter(|o| overlay::is_menu(o)) {
        theme.cover(body);
        overlay::menu(app, open, theme, frame, body);
    }
    frame.render_widget(Paragraph::new(joined(theme, rule, &joints, "┴")), rule);
    let (line, start, keys) = footer_line(app, theme, width);
    let text = line.to_string();
    frame.render_widget(Paragraph::new(line), footer);
    footer_targets(app, theme, footer, start, &keys);
    if let Some(byte) = text.find("mouse ") {
        let x = footer.x + text[..byte].chars().count() as u16;
        let words = text[byte..]
            .split(" f2")
            .next()
            .map_or(0, |w| w.chars().count())
            + 3;
        theme.target(
            Rect::new(x, footer.y, words as u16, 1),
            Click::Key(KeyCode::F(2)),
        );
    }
}

fn pad_top(area: Rect) -> Rect {
    let top = u16::from(area.height >= 12);
    Rect::new(area.x, area.y + top, area.width, area.height - top)
}

fn joined(theme: &Theme, area: Rect, joints: &[u16], joint: &'static str) -> Line<'static> {
    let spans = (area.x..area.right()).map(|x| {
        let glyph = match joints.contains(&x) {
            true if theme.unicode => joint,
            true => "+",
            false => theme.glyphs.rule,
        };
        Span::styled(glyph, theme.border)
    });
    Line::from(spans.collect::<Vec<_>>())
}

const TABS: [(View, &str); 3] = [
    (View::Work, "home"),
    (View::Memory, "memory"),
    (View::Runs, "activity"),
];
const BRAND: usize = 7;

fn tab_gap(width: u16) -> usize {
    if width >= 48 { 3 } else { 1 }
}

fn draw_header(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect, shown: View) {
    let g = theme.glyphs;
    let brand = if area.width >= 40 { "ren.   " } else { "" };
    let mut left = vec![Span::styled(brand, theme.accent)];
    let mut at = area.x + brand.len() as u16;
    for (view, name) in TABS {
        let style = if view == shown {
            theme.accent
        } else {
            theme.muted
        };
        left.push(Span::styled(name, style));
        left.push(Span::raw(" ".repeat(tab_gap(area.width))));
        theme.target(
            Rect::new(at, area.y, name.len() as u16, 1),
            super::app::Click::View(view),
        );
        at += (name.len() + tab_gap(area.width)) as u16;
    }
    let (dot, label, style) = match &app.workspace {
        _ if app.offline => (g.offline, "offline", theme.error),
        None if app.exploring => (g.offline, "no model yet", theme.attention),
        None => (g.offline, "connecting", theme.muted),
        Some(w) => match app.model().unwrap_or(&w.model) {
            ModelSettings::Mock { .. } => (g.online, "mock (not a live model)", theme.attention),
            model if model.is_local() => (g.online, "local", theme.accent),
            ModelSettings::OpenaiCompatible { .. } => (g.online, "cloud", theme.attention),
        },
    };
    let status = vec![
        Span::styled(format!("{dot} "), style),
        Span::styled(label, theme.muted),
    ];
    let used: usize = left.iter().map(Span::width).sum();
    let room = usize::from(area.width).saturating_sub(used + label.len() + 14);
    let mut right = Vec::new();
    if let Some(workspace) = app.workspace.as_ref().filter(|_| room >= 12) {
        let model = match app.model().unwrap_or(&workspace.model) {
            ModelSettings::OpenaiCompatible { name, .. } if area.width >= 110 => {
                format!("{}   ", name.as_str())
            }
            _ => String::new(),
        };
        let path = tail(
            &theme.path(&workspace.root),
            room.saturating_sub(model.len()).min(48),
            g.ellipsis,
        );
        right.push(Span::styled(format!("{path}   {model}"), theme.muted));
    }
    right.extend(status);
    right.push(Span::styled("   ctrl+k", theme.muted));
    if used + right.iter().map(Span::width).sum::<usize>() >= usize::from(area.width) {
        right = vec![Span::styled(dot, style)];
    }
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

fn draw_underline(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    shown: View,
    joints: &[u16],
) {
    let brand = if area.width >= 40 { BRAND } else { 0 };
    let place = |wanted: View| {
        let mut x = brand;
        for (view, name) in TABS {
            if view == wanted {
                return (x, name.len());
            }
            x += name.len() + tab_gap(area.width);
        }
        (brand, 4)
    };
    let (mut start, mut length) = place(shown);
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
    let mut line = joined(theme, area, joints, "┬");
    for span in line.spans.iter_mut().skip(start).take(length) {
        *span = Span::styled(theme.glyphs.underline, theme.accent);
    }
    frame.render_widget(Paragraph::new(line), area);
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
fn footer_line(app: &App, theme: &Theme, width: u16) -> (Line<'static>, u16, String) {
    let g = theme.glyphs;
    let sep = g.sep;
    let count = app.agents.len();
    let plural = if count == 1 { "" } else { "s" };
    let left = match &app.workspace {
        // Team shows the model in the agent's profile.
        Some(_) if count > 0 && app.view == View::Team => format!("{count} agent{plural}"),
        Some(_) if app.view == View::Runs => format!("latest {} tasks", app.runs.len()),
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
        _ if matches!(app.overlay, Some(Overlay::Question(_))) => {
            format!("o allow once {sep} a always {sep} d deny {sep} esc later")
        }
        _ if app.overlay.is_some() => {
            format!("esc back {sep} ctrl+k actions {sep} ctrl+d detach")
        }
        View::Work if app.lounging() => format!(
            "left/right choose {sep} down journal {sep} enter open {sep} / actions {sep} ? help"
        ),
        View::Work if app.steps.focus.is_some() => {
            format!("up/down move {sep} enter open {sep} a all {sep} esc leave")
        }
        View::Work if app.conversation.is_empty() && app.runs.is_empty() => {
            format!("down picks a starter {sep} ? help {sep} ctrl+d detach")
        }
        View::Work if app.active_run().is_some() => {
            format!("ctrl+c stop {sep} ctrl+k everything {sep} ctrl+d detach")
        }
        View::Work => {
            format!("/ actions {sep} ctrl+k everything {sep} ? help {sep} ctrl+d detach")
        }
        View::Memory => format!("{} {sep} ? help", app.memory.keys(sep)),
        View::Team => format!("{} {sep} ? help", team_keys(app, sep)),
        View::Runs => format!(
            "up/down task {sep} enter open {sep} c context {sep} s stop {sep} / search {sep} ? help"
        ),
    };
    let mouse = format!(
        "mouse {} {sep} f2",
        if app.prefs.mouse { "on" } else { "off" }
    );
    let roomy = |text: &String| text.chars().count() + keys.chars().count() < usize::from(width);
    let with_mouse = if left.is_empty() {
        mouse
    } else {
        format!("{left} {sep} {mouse}")
    };
    let left = if roomy(&with_mouse) {
        with_mouse
    } else if roomy(&left) {
        left
    } else {
        String::new()
    };
    let keys = fit(&keys, usize::from(width), g.ellipsis);
    let spans = highlighted(theme, &keys);
    if left.is_empty() {
        return (Line::from(spans), 0, keys);
    }
    let start = usize::from(width).saturating_sub(keys.chars().count()) as u16;
    (
        ends(vec![Span::styled(left, theme.muted)], spans, width),
        start,
        keys,
    )
}

fn hint_click(app: &App, key: &str) -> Option<Click> {
    if let Some(c) = key.strip_prefix("ctrl+") {
        let c = c.chars().next().filter(|_| c.chars().count() == 1)?;
        return (!matches!(c, 'd' | 'c')).then_some(Click::Ctrl(c));
    }
    match key {
        "enter" => Some(Click::Key(KeyCode::Enter)),
        "esc" => Some(Click::Key(KeyCode::Esc)),
        _ if key.chars().count() == 1 => {
            let typing = app.view == View::Work && !app.lounging();
            let c = key.chars().next()?;
            (!typing).then_some(Click::Key(KeyCode::Char(c)))
        }
        _ => None,
    }
}

fn footer_targets(app: &App, theme: &Theme, area: Rect, start: u16, keys: &str) {
    if matches!(app.overlay, Some(Overlay::Question(_) | Overlay::Setup(_))) {
        return;
    }
    let sep = format!(" {} ", theme.glyphs.sep);
    let mut at = area.x + start;
    for (n, hint) in keys.split(&sep).enumerate() {
        if n > 0 {
            at += sep.chars().count() as u16;
        }
        let width = hint.chars().count() as u16;
        let key = hint.split(' ').next().unwrap_or("");
        if let Some(click) = hint_click(app, key) {
            theme.target(Rect::new(at, area.y, width, 1), click);
        }
        at += width;
    }
}

fn highlighted(theme: &Theme, keys: &str) -> Vec<Span<'static>> {
    let sep = format!(" {} ", theme.glyphs.sep);
    let mut spans = Vec::new();
    for (n, hint) in keys.split(&sep).enumerate() {
        if n > 0 {
            spans.push(Span::styled(sep.clone(), theme.muted));
        }
        let (key, does) = hint.split_at(hint.find(' ').unwrap_or(hint.len()));
        spans.push(Span::styled(key.to_owned(), theme.accent));
        spans.push(Span::styled(does.to_owned(), theme.muted));
    }
    spans
}

/// What the keys do for the chosen row.
pub(super) fn team_keys(app: &App, sep: &str) -> String {
    match app.agents.get(app.team_index) {
        Some(agent) if app.current_run(&agent.name).is_some() => {
            format!(
                "enter inspect {sep} s stop {sep} t tasks {sep} m memory {sep} p permissions {sep} e edit"
            )
        }
        Some(_) => {
            format!(
                "enter talk {sep} t tasks {sep} m memory {sep} p permissions {sep} e edit {sep} + new"
            )
        }
        None => format!("enter create {sep} ctrl+k actions"),
    }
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
        let hint = match &app.composer.helper {
            Some(helper) => format!("What should @{helper} do? esc makes it a normal message"),
            None => format!("{PLACEHOLDER} @{}{}", app.selected, g.ellipsis),
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{} ", g.pointer), theme.accent),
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
            Span::styled(format!("{mark} "), theme.accent),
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

fn composer_height(input: &Input, area: Rect) -> u16 {
    let lines = input.lines.len() as u16;
    match (area.width >= 40 && area.height >= 14, area.height >= 6) {
        (true, _) => lines + 3,
        (false, true) => lines + 2,
        (false, false) => lines + 1,
    }
}

fn recipient(app: &App, theme: &Theme) -> Vec<Span<'static>> {
    let here = Span::styled(format!("@{}", app.selected), theme.accent);
    let other = |lead: &'static str, agent: &AgentName| {
        vec![
            Span::styled(lead, theme.attention),
            Span::styled(format!("@{agent}"), theme.accent),
        ]
    };
    let asking = |helper: &AgentName| {
        let mut spans = other("ask ", helper);
        spans.extend([Span::styled(" for ", theme.muted), here.clone()]);
        spans
    };
    match app.intent() {
        Intent::Delegate(helper, _) => asking(&helper),
        Intent::SendTo(agent, _) if agent != app.selected => other("send to ", &agent),
        Intent::Switch(agent) if agent != app.selected => other("switch to ", &agent),
        Intent::UnknownAgent(name) if app.choices().is_empty() => vec![Span::styled(
            format!("no agent @{}", clean(name)),
            theme.attention,
        )],
        Intent::Send(text) if super::intent::sizable(text) => {
            vec![here, Span::styled("  a bigger job? try /goal", theme.muted)]
        }
        _ => match &app.composer.helper {
            Some(helper) => asking(helper),
            None => vec![here],
        },
    }
}

fn draw_composer(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect, input: &Input) {
    let g = theme.glyphs;
    let boxed = area.height >= input.lines.len() as u16 + 3 && area.width >= 40;
    let mut who = Vec::new();
    if let Some(face) = app.face(theme, &app.selected) {
        who.extend([face, Span::raw(" ")]);
    }
    who.extend(recipient(app, theme));
    let inner = if boxed {
        let rect = Rect::new(area.x, area.y, area.width, area.height - 1);
        theme.panel(frame, rect, theme.surface)
    } else {
        Rect::new(
            area.x,
            area.y + 1.min(area.height),
            area.width,
            area.height.saturating_sub(1),
        )
    };
    let mut title = vec![Span::raw(" ")];
    title.extend(who);
    title.push(Span::raw(" "));
    let width: usize = title.iter().map(Span::width).sum();
    let place = if boxed {
        Rect::new(
            area.x + 2,
            area.y,
            (width as u16).min(area.width.saturating_sub(4)),
            1,
        )
    } else {
        Rect::new(area.x, area.y, area.width, 1.min(area.height))
    };
    frame.render_widget(
        Paragraph::new(Line::from(title).style(theme.surface)),
        place,
    );
    frame.render_widget(Paragraph::new(input.lines.clone()), inner);
    if boxed {
        let (sep, more) = (g.sep, g.more);
        let keys = if app.composer.is_empty() {
            format!(
                "to @{} {more} {sep} + file {sep} ask someone {more} {sep} actions",
                app.selected
            )
        } else {
            format!("alt+enter new line {sep} ctrl+e editor {sep} ctrl+p previous")
        };
        let about = match &app.workspace {
            Some(w) if area.width >= 72 => {
                let model = app.model().unwrap_or(&w.model);
                let place = if model.is_local() { "local" } else { "hosted" };
                format!("{} {sep} {place} {sep} read-only", model_name(model))
            }
            _ => "read-only".to_owned(),
        };
        let room = usize::from(area.width).saturating_sub(about.chars().count() + 14);
        let row = ends(
            vec![
                Span::raw(" "),
                Span::styled(fit(&keys, room, g.ellipsis), theme.muted),
            ],
            vec![
                Span::styled(format!("{about}  "), theme.muted),
                Span::styled(format!("enter {} ", g.enter), theme.accent),
            ],
            area.width,
        );
        let below = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        frame.render_widget(Paragraph::new(row), below);
        if app.composer.is_empty() {
            composer_targets(theme, below, &keys, sep, &app.selected);
        } else {
            theme.target(
                Rect::new(below.right().saturating_sub(9), below.y, 8, 1),
                Click::Key(KeyCode::Enter),
            );
        }
    }
    if app.overlay.is_none() {
        let (row, column) = input.cursor;
        let x = inner.x + (2 + column).min(inner.width.saturating_sub(1));
        let y = inner.y + row.min(inner.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
}

pub(super) fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

// `main` is Ren itself; any other agent brings its own creature.
pub(super) fn companion(app: &App) -> Figure {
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
    let mut cat = theme.figure(companion(app));
    if let Some(said) = remark(app) {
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

pub(super) fn remark(app: &App) -> Option<&str> {
    let facts = app.pet_facts();
    let slow = facts.slow.then(|| {
        if app.model().is_some_and(ModelSettings::is_local) {
            "the gpu is having a moment."
        } else {
            "still thinking out there."
        }
    });
    let hint = app.pet.unmet().then_some("ctrl+g says hi");
    app.pet.says().or(slow).or(hint)
}

fn column(area: Rect) -> Rect {
    let width = area.width.min(COLUMN);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y,
        width,
        area.height,
    )
}

fn draw_work(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    body: Rect,
    notice: Option<Line<'static>>,
) -> Vec<u16> {
    let lounging = app.lounging();
    let wide = app.prefs.rail && !lounging && body.width >= SIDEBAR_AT && body.height >= 10;
    app.wide.set(body.width >= SIDEBAR_AT && body.height >= 10);
    let very_wide = body.width >= ASIDE_AT && body.height >= 20 && !app.conversation.is_empty();
    let mut joints = Vec::new();
    let mut center = body;
    if wide {
        let split = super::kit::split_rail(theme, frame, body, sidebar::WIDTH + 1);
        joints.push(split.joint);
        sidebar::draw(app, theme, frame, pad_top(split.rail), !very_wide);
        center = split.main;
        if very_wide {
            let joint = center.right().saturating_sub(ASIDE + 2);
            super::kit::divider(theme, frame, joint, body);
            joints.push(joint);
            let aside = Rect::new(joint + 3, body.y, ASIDE - 1, body.height);
            sidebar::aside(app, theme, frame, pad_top(aside));
            center.width = joint.saturating_sub(center.x + 2);
        }
    }
    let center = column(center);
    let input = input_lines(app, theme, center.width);
    let height = composer_height(&input, center).min(center.height);
    let note = u16::from(notice.is_some() && center.height > height + 2);
    let [talk, said, composer] = Layout::vertical([
        Constraint::Min(0),
        Constraint::Length(note),
        Constraint::Length(height),
    ])
    .areas(center);
    if lounging {
        lounge::draw(app, theme, frame, talk);
    } else if app.conversation.is_empty() {
        welcome::draw(app, theme, frame, talk);
    } else {
        conversation(app, theme, frame, talk, wide);
    }
    if let Some(notice) = notice {
        frame.render_widget(Paragraph::new(notice), said);
    }
    draw_composer(app, theme, frame, composer, &input);
    if app.overlay.is_none() {
        let above = Rect::new(center.x, body.y, center.width, composer.y - body.y);
        let column = composer.x + 4 + input.cursor.1;
        suggest::draw(app, theme, frame, above, column);
    }
    joints
}

fn conversation(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect, wide: bool) {
    let g = theme.glyphs;
    let area = if wide {
        pad_top(area)
    } else {
        let mut area = area;
        if let Some(bar) = sidebar::bar(app, theme, usize::from(area.width)) {
            let [top, _, rest] = Layout::vertical([
                Constraint::Length(1),
                Constraint::Length(u16::from(area.height >= 10)),
                Constraint::Min(0),
            ])
            .areas(area);
            frame.render_widget(Paragraph::new(bar), top);
            area = rest;
        }
        let rows = theme.creature_rows() as u16;
        if area.height >= rows + 10 && app.prefs.mascot {
            let [talk, below] = Layout::vertical([Constraint::Min(0), Constraint::Length(rows)])
                .spacing(1)
                .areas(area);
            frame.render_widget(Paragraph::new(company(app, theme, true)), below);
            theme.seat(Rect::new(below.x, below.y, CAT, rows), below);
            talk
        } else {
            area
        }
    };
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
                if let Some(report) = &message.report {
                    labelled = Some(message.run);
                    lines.push(Line::default());
                    lines.extend(inline::report_header(app, theme, report));
                } else if labelled != Some(message.run) {
                    labelled = Some(message.run);
                    let who = app
                        .runs
                        .iter()
                        .find(|r| r.id == message.run)
                        .map_or_else(|| app.selected.to_string(), |r| r.agent.to_string());
                    lines.push(Line::default());
                    let face = protocol::AgentName::try_from(who.clone())
                        .ok()
                        .and_then(|name| app.face(theme, &name));
                    let mut spans: Vec<Span<'static>> =
                        face.into_iter().flat_map(|f| [f, Span::raw(" ")]).collect();
                    spans.push(Span::styled(who, theme.accent));
                    lines.push(Line::from(spans));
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
                let content = match &message.report {
                    Some(_) => message
                        .content
                        .split_once('\n')
                        .map_or(message.content.as_str(), |(_, said)| said),
                    None => &message.content,
                };
                if !content.is_empty() {
                    transcript.text(&mut lines);
                    let inner = width.saturating_sub(2);
                    transcript.parts(markdown::render(theme, content, inner, app.raw));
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
        if message.report.is_none() {
            lines.extend(attention::tree(app, theme, message.run, width));
        }
        if let Some(approval) = app
            .pending_here()
            .filter(|a| attention::under(app, a.run, message.run))
        {
            let (rows, hits) = inline::permission(app, theme, approval, width, true);
            transcript.mark(lines.len(), hits);
            lines.extend(rows);
        }
        if next.is_none() {
            let (rows, hits) = inline::report_actions(app, theme, width);
            transcript.mark(lines.len(), hits);
            lines.extend(rows);
        }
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
    transcript.draw(app, theme, frame, area);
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
    hits: Vec<inline::Hit>,
}

impl Transcript {
    fn mark(&mut self, pending: usize, hits: Vec<inline::Hit>) {
        let base = self.height + pending;
        self.hits.extend(
            hits.into_iter()
                .map(|(line, x, width, click)| (base + line, x, width, click)),
        );
    }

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

    fn draw(&self, app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
        let rows = usize::from(area.height);
        let top = self.top(app, rows, area.width);
        for (line, x, width, click) in &self.hits {
            let (line, x, width) = (*line, *x, *width);
            if line >= top && line < top + rows {
                let at = Rect::new(area.x + x, area.y + (line - top) as u16, width, 1);
                theme.target(at.intersection(area), click.clone());
            }
        }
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

fn composer_targets(theme: &Theme, row: Rect, keys: &str, sep: &str, agent: &AgentName) {
    let names = [
        (format!("to @{agent} {}", theme.glyphs.more), Click::Picker),
        ("+ file".to_owned(), Click::Key(KeyCode::Char('@'))),
        (
            format!("ask someone {}", theme.glyphs.more),
            Click::Act("ask"),
        ),
        ("actions".to_owned(), Click::Key(KeyCode::Char('/'))),
    ];
    let gap = format!(" {sep} ").chars().count() as u16;
    let mut at = row.x + 1;
    for (label, click) in names {
        let width = label.chars().count() as u16;
        if keys.contains(&label) {
            theme.target(Rect::new(at, row.y, width, 1).intersection(row), click);
        }
        at += width + gap;
    }
}
