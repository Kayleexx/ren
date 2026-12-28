mod input;
mod transcript;

use input::{composer_height, draw_composer, input_lines};
use transcript::conversation;

use super::{
    app::{App, Click, Overlay, SLIDE, View},
    avatar::Mood,
    changes,
    layout::inset,
    lounge, memory_view, overlay, runs, setup_view, sidebar, suggest,
    tasks::state,
    team,
    theme::{Figure, Theme, ends, fit},
    welcome,
};
use protocol::{AgentView, ModelSettings, ServerKind, state::AgentState};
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
pub(super) const CAT: u16 = super::pet::WIDTH as u16;

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>) {
    frame.render_widget(Block::new().style(theme.base), frame.area());
    // Setup is a screen of its own: nothing of the workspace shows behind it.
    if let Some(Overlay::Setup(setup)) = app.page() {
        setup_view::draw(app, setup, theme, frame);
        if let Some(open) = app.overlay.as_ref().filter(|o| overlay::is_menu(o)) {
            let mut area = inset(frame.area());
            area.height = area.height.saturating_sub(2);
            theme.cover(area);
            overlay::menu(app, open, theme, frame, area);
        }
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
    let page = app.page();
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

pub(super) fn tabs(app: &App, shown: View) -> Vec<(View, &'static str)> {
    [
        (View::Work, "home"),
        (View::Memory, "memory"),
        (View::Runs, "activity"),
    ]
    .into_iter()
    .filter(|(view, _)| *view == shown || app.shows(*view))
    .collect()
}

const BRAND: usize = 7;

fn tab_gap(width: u16) -> usize {
    if width >= 48 { 3 } else { 1 }
}

fn draw_header(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect, shown: View) {
    let g = theme.glyphs;
    let brand = if area.width >= 40 { "ren.   " } else { "" };
    let mut left = vec![Span::styled(brand, theme.accent)];
    let mut at = area.x + brand.len() as u16;
    for (view, name) in tabs(app, shown) {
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
        None if app.exploring && !app.conversation.is_empty() => {
            (g.offline, "example, not live", theme.attention)
        }
        None if app.exploring => (g.offline, "no model yet", theme.attention),
        None => (g.offline, "connecting", theme.muted),
        Some(w) => match app.model().unwrap_or(&w.model) {
            ModelSettings::Mock { .. } => (g.online, "mock (not a live model)", theme.attention),
            model if model.is_local() => (g.online, "local", theme.accent),
            model if let Some(app) = model.app() => (g.online, app, theme.accent),
            model if model.uses_plan() => (g.online, "ChatGPT plan", theme.accent),
            ModelSettings::OpenaiCompatible { .. } => (g.online, "online", theme.attention),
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
    let elsewhere = app.bypassed_elsewhere();
    if app.bypassing() || elsewhere {
        let room = usize::from(area.width);
        match changes::label(theme, room - used.min(room), elsewhere) {
            Some(label) => right = vec![label],
            None => {
                left = changes::label(theme, room + 1, elsewhere)
                    .into_iter()
                    .collect();
                right.clear();
            }
        }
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
        for (view, name) in tabs(app, shown) {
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
        let text = format!(
            "lost touch with Ren in the background {sep} it reconnects by itself {sep} ctrl+r starts it"
        );
        (text, theme.error)
    } else if app.sending {
        (format!("saving{}", theme.glyphs.ellipsis), theme.muted)
    } else if let Some(notice) = &app.notice {
        (notice.clone(), theme.attention)
    } else if let Some(headline) = app
        .attention
        .headline(theme.glyphs.sep, app.prefs.quiet)
        .filter(|_| {
            !matches!(&app.overlay, Some(Overlay::Review(open)) if app.attention.only_review(open.run()))
        })
    {
        (headline, theme.attention)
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

pub(super) fn provider(model: &ModelSettings) -> String {
    match model {
        ModelSettings::Mock { .. } => "mock".to_owned(),
        _ if let Some(app) = model.app() => app.to_owned(),
        _ if model.uses_plan() => "ChatGPT plan".to_owned(),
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
            .unwrap_or("your own server")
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
        Some(_) if app.view == View::Runs => match app.runs.len() {
            0 => "no tasks yet".to_owned(),
            n => super::kit::many(n, "task"),
        },
        Some(w) if count > 0 => {
            let busy = app.busy();
            let busy = if busy > 0 {
                format!(" {sep} {busy} working")
            } else {
                String::new()
            };
            let model = app.model().unwrap_or(&w.model);
            let pays = match (app.payer_changed(), model.app()) {
                (Some(_), Some(name)) => name.to_owned(),
                (None, Some(name)) => format!("{name}, {}", super::sure::payer(model)),
                _ => provider(model),
            };
            if app.agents.len() == 1 && app.busy() == 0 {
                pays
            } else {
                format!("{count} agent{plural}{busy} {sep} {pays}")
            }
        }
        None if app.exploring && !app.conversation.is_empty() => {
            format!("example, not live {sep} /model sets one up")
        }
        None if app.exploring => format!("no model {sep} /model sets one up"),
        _ => String::new(),
    };
    let keys = match app.view {
        _ if matches!(app.overlay, Some(Overlay::Question(..))) => {
            let Some(Overlay::Question(operation, _)) = &app.overlay else {
                return (Line::default(), 0, String::new());
            };
            match app.attention.approval(*operation) {
                Some(_) => format!(
                    "left/right choose {sep} enter answer {sep} up/down scroll {sep} esc later"
                ),
                None => "esc back".to_owned(),
            }
        }
        _ if app.overlay.is_some() => {
            format!("esc back {sep} ctrl+k actions {sep} ctrl+d leave")
        }
        View::Work if app.lounging() => format!(
            "left/right choose {sep} down what happened {sep} enter open {sep} / actions {sep} ? help"
        ),
        View::Work if app.steps.focus.is_some() => {
            format!("up/down move {sep} enter open {sep} alt+a all {sep} esc leave")
        }
        View::Work if app.conversation.is_empty() && app.runs.is_empty() => {
            format!("down picks an example {sep} / actions {sep} ? help {sep} ctrl+d leave")
        }
        View::Work if app.active_run().is_some_and(|run| !app.held(run.id)) => {
            format!("ctrl+c stop {sep} ctrl+k find anything {sep} ctrl+d leave, work goes on")
        }
        View::Work => {
            format!("/ actions {sep} ctrl+k find anything {sep} ? help {sep} ctrl+d leave")
        }
        View::Memory => held(&format!("{} {sep} ? help", app.memory.keys(sep)), sep),
        View::Team => held(&format!("{} {sep} ? help", team_keys(app, sep)), sep),
        View::Runs => {
            let stops = app
                .shortcuts()
                .iter()
                .any(|(k, _)| *k == KeyCode::Char('s'));
            let stop = if stops {
                format!(" {sep} alt+s stop")
            } else {
                String::new()
            };
            format!("up/down task {sep} enter open {sep} type to search{stop} {sep} ? help")
        }
    };
    let mouse = format!(
        "mouse {} {sep} f2",
        if app.prefs.mouse { "on" } else { "off" }
    );
    let roomy = |text: &String| text.chars().count() + keys.chars().count() < usize::from(width);
    let with_mouse = if app.prefs.mouse {
        left.clone()
    } else if left.is_empty() {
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
    if matches!(app.overlay, Some(Overlay::Question(..) | Overlay::Setup(_))) {
        return;
    }
    let sep = format!(" {} ", theme.glyphs.sep);
    let mut at = area.x + start;
    for (n, hint) in keys.split(&sep).enumerate() {
        if n > 0 {
            at += sep.chars().count() as u16;
        }
        let width = hint.chars().count() as u16;
        let hint = hint.strip_prefix(HOLD).unwrap_or(hint);
        let key = hint.split(' ').next().unwrap_or("");
        let key = key.strip_prefix("alt+").unwrap_or(key);
        if let Some(click) = hint_click(app, key) {
            theme.target(Rect::new(at, area.y, width, 1), click);
        }
        at += width;
    }
}

const HOLD: &str = "hold alt: ";

pub(super) fn held(keys: &str, sep: &str) -> String {
    let sep = format!(" {sep} ");
    let lettered = |hint: &&str| {
        let mut key = hint.split(' ').next().unwrap_or_default().chars();
        key.next().is_some_and(char::is_alphabetic) && key.next().is_none()
    };
    let (letters, others): (Vec<&str>, Vec<&str>) = keys.split(&sep).partition(lettered);
    let letters = (!letters.is_empty()).then(|| format!("{HOLD}{}", letters.join(&sep)));
    let others = (!others.is_empty()).then(|| others.join(&sep));
    others
        .into_iter()
        .chain(letters)
        .collect::<Vec<_>>()
        .join(&sep)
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
                "enter see its task {sep} s stop {sep} t tasks {sep} m memory {sep} p permissions {sep} e edit"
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
    let mut cat = theme.small(companion(app));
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
    if let Some(waits) = app.waits() {
        return Some(waits);
    }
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

pub(super) fn status(app: &App, theme: &Theme, agent: &AgentView) -> (&'static str, Style) {
    if app.attention.waits_on(&agent.name) {
        return ("needs you", theme.attention);
    }
    match (app.current_run(&agent.name), app.mood(agent)) {
        _ if agent.status == AgentState::Disabled => ("disabled", theme.muted),
        (Some(run), _) => (state(run), theme.accent),
        (None, Mood::Failed) => ("last task failed", theme.error),
        (None, Mood::Done) => ("just finished", theme.accent),
        (None, Mood::Sleeping) => ("resting", theme.muted),
        (None, _) => ("ready", theme.muted),
    }
}

// The model by name; a hosted one also says where requests go.
pub(super) fn model_name(model: &ModelSettings) -> String {
    match model {
        _ if model.signs_in() => model.describe(),
        ModelSettings::OpenaiCompatible { name, .. } if model.is_local() => {
            name.as_str().to_owned()
        }
        ModelSettings::OpenaiCompatible { name, .. } => {
            format!("{} at {}", name.as_str(), provider(model))
        }
        ModelSettings::Mock { .. } => model.describe(),
    }
}
