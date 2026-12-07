//! The workspace shell and its three views. Every daemon or model string is cleaned first.

use super::{
    app::{App, Overlay, SLIDE, View, elapsed, unfinished},
    overlay, setup_view,
    theme::{Theme, ends, fit, wrap},
};
use protocol::{ModelSettings, Role, ServerKind, state::AgentState, state::RunState};
use ratatui::{
    Frame,
    layout::{Constraint, Layout, Rect},
    style::Style,
    text::{Line, Span},
    widgets::{Block, Paragraph},
};

const MAX_WIDTH: u16 = 140;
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
    if let Some(open) = &app.overlay {
        overlay::draw(app, open, theme, frame);
    }
}

/// A column no wider than is comfortable to read.
pub(super) fn column(area: Rect, width: u16) -> Rect {
    let width = area.width.min(width);
    Rect::new(
        area.x + (area.width - width) / 2,
        area.y,
        width,
        area.height,
    )
}

fn draw_workspace(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    let area = column(frame.area(), MAX_WIDTH);
    let roomy = area.width >= 44 && area.height >= 18;
    let inner = if roomy {
        theme.panel(frame, area, Style::new())
    } else {
        column(area, area.width.saturating_sub(2))
    };
    let width = inner.width;

    let input = input_lines(app, width);
    let composing = app.view == View::Work;
    // The composer gives up its frame, then its hints, before the input itself.
    let boxed = roomy;
    let airy = boxed && inner.height >= 24;
    let composer_height = match (composing, boxed, inner.height >= 9) {
        (false, ..) => 0,
        (true, true, _) => input.len() as u16 + if airy { 6 } else { 4 },
        (true, false, true) => input.len() as u16 + 2,
        (true, false, false) => input.len() as u16 + 1,
    };
    let notice = notice(app, theme, width);
    let spaced = u16::from(inner.height >= 14);
    let [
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
    match app.view {
        View::Work => draw_work(app, theme, frame, body),
        View::Team => draw_team(app, theme, frame, body),
        View::Memory => draw_memory(theme, frame, body),
    }
    if let Some(notice) = notice {
        frame.render_widget(Paragraph::new(notice), status);
    }
    if composing {
        draw_composer(app, theme, frame, composer, &input, boxed);
    }
    frame.render_widget(Paragraph::new(theme.rule(width)), rule);
    frame.render_widget(Paragraph::new(footer_line(app, theme, width)), footer);
}

fn draw_header(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let g = theme.glyphs;
    let (dot, label, style) = match &app.workspace {
        _ if app.offline => (g.offline, "offline", theme.error),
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
    } else {
        (app.notice.clone()?, theme.attention)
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
        Some(w) if count > 0 => format!("{count} agent{plural} {sep} {}", provider(&w.model)),
        _ => String::new(),
    };
    let keys = match app.view {
        View::Work if app.active_run().is_some() => {
            format!("ctrl+c cancel {sep} ctrl+d detach")
        }
        View::Work | View::Memory => format!("? help {sep} ctrl+d detach"),
        View::Team => format!("{} select {sep} enter open {sep} + new", g.arrows),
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

fn input_lines(app: &App, width: u16) -> Vec<String> {
    let lines = wrap(&app.composer, usize::from(width).saturating_sub(6));
    let skip = lines.len().saturating_sub(MAX_INPUT_LINES);
    lines.into_iter().skip(skip).collect()
}

fn draw_composer(
    app: &App,
    theme: &Theme,
    frame: &mut Frame<'_>,
    area: Rect,
    input: &[String],
    boxed: bool,
) {
    let inner = if boxed {
        theme.panel(frame, area, theme.surface)
    } else {
        area
    };
    let g = theme.glyphs;
    let mut lines = vec![ends(
        vec![Span::styled(format!("@{}", app.selected), theme.accent)],
        vec![Span::styled("read-only", theme.muted)],
        inner.width,
    )];
    for (number, text) in input.iter().enumerate() {
        let mark = if number == 0 { g.pointer } else { " " };
        let content = if app.composer.is_empty() {
            Span::styled(
                fit(
                    &format!("{PLACEHOLDER}{}", g.ellipsis),
                    usize::from(inner.width).saturating_sub(2),
                    g.ellipsis,
                ),
                theme.muted,
            )
        } else {
            Span::raw(text.clone())
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{mark} "), theme.muted),
            content,
        ]));
    }
    let airy = boxed && usize::from(inner.height) >= input.len() + 4;
    if airy {
        lines.insert(1, Line::default());
        lines.push(Line::default());
    }
    if usize::from(inner.height) > lines.len() {
        let sep = g.sep;
        let keys = if app.composer.is_empty() {
            format!("@ agents {sep} / actions")
        } else {
            "alt+enter new line".to_owned()
        };
        lines.push(ends(
            vec![Span::styled(keys, theme.muted)],
            vec![Span::styled(format!("enter {}", g.enter), theme.accent)],
            inner.width,
        ));
    }
    if app.overlay.is_none() {
        let typed = match input.last() {
            Some(last) if !app.composer.is_empty() => Span::raw(last.as_str()).width() as u16,
            _ => 0,
        };
        let x = inner.x + (2 + typed).min(inner.width.saturating_sub(1));
        let above = input.len() as u16 + u16::from(airy);
        let y = inner.y + above.min(inner.height.saturating_sub(1));
        frame.set_cursor_position((x, y));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn label(status: RunState) -> &'static str {
    match status {
        RunState::Queued => "queued",
        RunState::Running => "working",
        RunState::Waiting => "waiting",
        RunState::Completed => "done",
        RunState::Failed => "failed",
        RunState::Cancelled => "cancelled",
    }
}

/// The empty Work view: a greeting, then recent work or things to try.
fn welcome(app: &App, theme: &Theme, area: Rect) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
    let (title, subtitle) = if app.runs.is_empty() {
        let ready = if app.agents.len() > 1 {
            "Your agents are ready."
        } else {
            "Your first agent is ready."
        };
        ("what are we working on?", ready.to_owned())
    } else if working == 0 {
        ("hey, you're back.", "Nothing is running.".to_owned())
    } else {
        let subtitle = format!("{working} working {} progress saved", g.sep);
        ("hey, you're back.", subtitle)
    };
    // The mascot is the first thing to give way when space is short.
    let width = if area.height >= 10 && app.prefs.mascot {
        area.width
    } else {
        0
    };
    let pose = app.pet.frame(app.pet_facts()).0;
    let subtitle = app.pet.says().map_or(subtitle, str::to_owned);
    let mut lines = if area.height >= 24 && area.width >= 80 && app.prefs.mascot {
        let mut large = theme.mascot_large(pose);
        large.push(Line::default());
        large.push(Line::styled(title.to_owned(), theme.strong));
        large.push(Line::styled(subtitle, theme.muted));
        large
    } else {
        theme.hero(pose, title, &subtitle, width)
    };
    lines.push(Line::default());
    let width = usize::from(area.width);
    if app.runs.is_empty() {
        lines.push(Line::styled("A FEW THINGS TO TRY", theme.muted));
        lines.extend(EXAMPLES.iter().map(|example| {
            Line::from(vec![
                Span::styled(format!("{} ", g.bullet), theme.accent),
                Span::raw(fit(example, width.saturating_sub(2), g.ellipsis)),
            ])
        }));
        return lines;
    }
    lines.push(Line::styled("RECENT", theme.muted));
    lines.extend(app.runs.iter().take(6).map(|run| {
        let (mark, style) = match run.status {
            RunState::Completed => (g.done, theme.accent),
            RunState::Failed | RunState::Cancelled => ("!", theme.attention),
            RunState::Queued | RunState::Running | RunState::Waiting => (g.online, theme.accent),
        };
        let who = format!("@{} {} {}", run.agent, g.sep, label(run.status));
        let room = width.saturating_sub(who.chars().count() + 4);
        ends(
            vec![
                Span::styled(format!("{mark} "), style),
                Span::raw(fit(&run.input, room, g.ellipsis)),
            ],
            vec![Span::styled(who, theme.muted)],
            area.width,
        )
    }));
    lines
}

fn duration(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m {}s", seconds / 60, seconds % 60),
        _ => format!("{}h {}m", seconds / 3_600, seconds % 3_600 / 60),
    }
}

fn draw_work(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    if app.conversation.is_empty() {
        let lines = welcome(app, theme, area);
        let spare = area.height.saturating_sub(lines.len() as u16) / 2;
        let middle = Rect::new(area.x, area.y + spare, area.width, area.height - spare);
        frame.render_widget(Paragraph::new(lines), middle);
        return;
    }
    let width = usize::from(area.width);
    let g = theme.glyphs;
    // Ren keeps the conversation company when there is room to spare.
    let area = if area.height >= 14 && app.prefs.mascot {
        let [talk, company] =
            Layout::vertical([Constraint::Min(0), Constraint::Length(5)]).areas(area);
        let mut cat = theme.mascot(app.pet.frame(app.pet_facts()).0);
        let slow = app.pet_facts().slow.then(|| {
            if app.workspace.as_ref().is_some_and(|w| w.model.is_local()) {
                "the gpu is having a moment."
            } else {
                "still thinking out there."
            }
        });
        if let Some(said) = app.pet.says().or(slow) {
            cat[2].spans.push(Span::raw("   "));
            cat[2]
                .spans
                .push(Span::styled(said.to_owned(), theme.muted));
        }
        frame.render_widget(Paragraph::new(cat), company);
        talk
    } else {
        area
    };
    let mut lines: Vec<Line<'static>> = Vec::new();
    let mut push = |text: &str, prefix: &str, style: Style| {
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
    let ask = format!("{} ", g.pointer);
    for (position, message) in app.conversation.iter().enumerate() {
        match message.role {
            Role::User => {
                if position > 0 {
                    push("", "", Style::new());
                }
                push(&message.content, &ask, theme.accent);
            }
            Role::Assistant => {
                if app.expanded {
                    for tool in &message.tools {
                        let tool = fit(tool, width.saturating_sub(4), g.ellipsis);
                        push(&tool, &format!("  {} ", g.sep), theme.muted);
                    }
                } else if let Some(first) = message.tools.first() {
                    let more = match message.tools.len() - 1 {
                        0 => String::new(),
                        n => format!(" +{n} more"),
                    };
                    let summary = fit(first, width.saturating_sub(24), g.ellipsis);
                    let summary = format!("{summary}{more} {} ctrl+o", g.sep);
                    push(&summary, &format!("  {} ", g.sep), theme.muted);
                }
                if !message.content.is_empty() {
                    push(&message.content, "  ", Style::new());
                }
            }
            Role::System | Role::Tool => {}
        }
        let next = app.conversation.get(position + 1);
        if next.is_some_and(|next| next.run == message.run) {
            continue;
        }
        let live = app.live.get(&message.run);
        let waiting = live.and_then(|l| l.waiting.as_deref());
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
                push(reason, "  ! ", theme.error);
            }
            RunState::Cancelled => push("cancelled", "  ! ", theme.attention),
            RunState::Queued => {
                let status = format!("{}{clock}", waiting.unwrap_or("queued"));
                push(&status, "  ", theme.muted);
            }
            RunState::Running | RunState::Waiting => {
                for activity in live.map(|l| l.activity.as_slice()).unwrap_or_default() {
                    push(activity, "  ", theme.muted);
                }
                if let Some(draft) = live.map(|l| &l.draft).filter(|d| !d.is_empty()) {
                    push("draft, not yet accepted", "  ", theme.attention);
                    push(draft, "  ", theme.muted);
                }
                let doing = match live {
                    Some(l) if !l.draft.is_empty() => "writing",
                    Some(l) if l.answered => "working",
                    _ => "waiting for the model",
                };
                let status = format!("{}{clock}", waiting.unwrap_or(doing));
                push(&status, "  ", theme.muted);
            }
            RunState::Completed => {
                if let Some((run, took, at)) = app.finished
                    && run == message.run
                {
                    // Bright for a moment, then it settles.
                    let fresh = app.pet.now.saturating_duration_since(at).as_secs() < 2;
                    let style = if fresh { theme.accent } else { theme.muted };
                    let done = format!("done {} {}", g.sep, duration(took.as_secs()));
                    push(&done, &format!("  {} ", g.done), style);
                }
            }
        }
    }

    let height = usize::from(area.height);
    let hidden = lines.len().saturating_sub(height);
    let top = hidden.saturating_sub(usize::from(app.scroll));
    let visible: Vec<Line<'_>> = lines.into_iter().skip(top).take(height).collect();
    frame.render_widget(Paragraph::new(visible), area);
}

fn draw_team(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let mut entries: Vec<(String, String)> = app
        .agents
        .iter()
        .map(|agent| {
            let status = match agent.status {
                AgentState::Active => "working",
                AgentState::Disabled => "disabled",
                AgentState::Created | AgentState::Ready | AgentState::Resting => "ready",
            };
            (
                format!("@{}  {} {status}", agent.name, theme.glyphs.sep),
                agent.purpose.clone(),
            )
        })
        .collect();
    entries.push(("+ new agent".to_owned(), "A name and a purpose.".to_owned()));
    let mut lines = vec![Line::styled("YOUR AGENTS", theme.muted)];
    // Two rows each, so keep the chosen one on screen.
    let range = super::theme::window(
        app.team_index,
        entries.len(),
        usize::from(area.height.saturating_sub(1)) / 2,
    );
    for (index, (title, description)) in entries.iter().enumerate() {
        if range.contains(&index) {
            let selected = index == app.team_index;
            lines.extend(theme.choice(selected, title, description, area.width));
        }
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_memory(theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let mut lines = vec![Line::styled("Memory is not available yet.", theme.strong)];
    lines.extend(
        wrap(
            "Each agent keeps its own conversation. Remembering facts across conversations \
             comes later.",
            usize::from(area.width),
        )
        .into_iter()
        .map(|line| Line::styled(line, theme.muted)),
    );
    frame.render_widget(Paragraph::new(lines), area);
}
