//! The onboarding screen. It grows with the terminal: two columns when wide, compact when small.

use super::{
    app::App,
    setup::{FIELDS, Item, PLACES, PROVIDERS, Setup, Step, server_name},
    theme::{Theme, ends, fit, window, wrap},
    view::column,
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

const NARROW: u16 = 76;
const WIDEST: u16 = 132;
const SIDE: u16 = 36;

pub(super) fn draw(app: &App, setup: &Setup, theme: &Theme, frame: &mut Frame<'_>) {
    let screen = frame.area();
    // Two thirds of a large terminal, never a small box in the middle of it.
    let wanted = (screen.width / 4 * 3).clamp(NARROW, WIDEST);
    let area = column(screen, wanted);
    let framed = area.width >= 40 && area.height >= 16;
    let width = area.width.saturating_sub(if framed { 4 } else { 2 });
    let available = usize::from(area.height.saturating_sub(if framed { 2 } else { 0 }));
    let columns = width >= 100 && available >= 24 && app.prefs.mascot;
    let step_width = if columns { width - SIDE - 3 } else { width };

    let title = if app.workspace.is_none() {
        "first launch"
    } else {
        "model setup"
    };
    let header = ends(
        vec![Span::styled("ren.", theme.accent)],
        vec![Span::styled(title, theme.muted)],
        width,
    );

    // Header, rule and footer are fixed; the step gets what remains.
    let room = available.saturating_sub(3);
    let pose = app.pet.frame(app.pet_facts()).0;
    let greeting = "a little home for your agents.";
    let mut body = Vec::new();
    if !columns && matches!(setup.step, Step::Place { .. }) && room >= 20 && app.prefs.mascot {
        body.extend(theme.hero(pose, "hey, i'm ren.", greeting, width));
        body.push(theme.rule(width));
    }
    if let Some(error) = &setup.error {
        body.extend(text(error, theme.error, step_width));
    }
    let left = room.saturating_sub(body.len() + 2);
    let step = step_lines(app, setup, theme, step_width, left);
    // Breathing room around a step, when the terminal has it to spare.
    if step.len() + body.len() + 2 <= room {
        body.push(Line::default());
        body.extend(step);
        body.push(Line::default());
    } else {
        body.extend(step);
    }
    body.truncate(room);
    let tallest = if columns { room.min(28) } else { 0 };
    body.resize(body.len().max(tallest), Line::default());

    let height = (body.len() as u16 + 3 + if framed { 2 } else { 0 }).min(area.height);
    let card = Rect::new(
        area.x,
        area.y + (area.height - height) / 2,
        area.width,
        height,
    );
    let inner = if framed {
        theme.panel(frame, card, Style::new())
    } else {
        column(card, width)
    };
    let rows = inner.height.saturating_sub(3);
    frame.render_widget(
        Paragraph::new(header),
        Rect::new(inner.x, inner.y, inner.width, 1),
    );
    let mut content = Rect::new(inner.x, inner.y + 1, inner.width, rows);
    if columns {
        let mut side = theme.mascot_large(pose);
        side.push(Line::default());
        side.push(Line::styled("hey, i'm ren.", theme.strong));
        side.push(Line::styled(greeting, theme.muted));
        let top = rows.saturating_sub(side.len() as u16) / 2;
        frame.render_widget(
            Paragraph::new(side),
            Rect::new(content.x + 4, content.y + top, SIDE - 4, rows - top),
        );
        content.x += SIDE + 3;
        content.width -= SIDE + 3;
        let top = rows.saturating_sub(trimmed(&body)) / 2;
        content.y += top;
        content.height -= top;
    }
    frame.render_widget(Paragraph::new(body), content);
    let bottom = Rect::new(inner.x, inner.y + 1 + rows, inner.width, 2);
    frame.render_widget(
        Paragraph::new(vec![
            theme.rule(inner.width),
            footer(setup, theme, inner.width),
        ]),
        bottom,
    );
}

/// Rows up to the last one with something on it.
fn trimmed(lines: &[Line<'_>]) -> u16 {
    let used = lines.iter().rposition(|l| l.width() > 0);
    used.map_or(0, |last| last as u16 + 1)
}

/// The main action stays on the right; hints shrink first.
fn footer(setup: &Setup, theme: &Theme, width: u16) -> Line<'static> {
    let g = theme.glyphs;
    let sep = g.sep;
    let (hint, action) = match &setup.step {
        Step::Models { .. } => (
            format!("{} select {sep} r rescan {sep} f refresh list", g.arrows),
            "enter choose",
        ),
        Step::Offer(_) => ("esc back".to_owned(), "enter download"),
        Step::Downloading { .. } => ("esc cancel download".to_owned(), ""),
        Step::Verifying | Step::Saving => ("esc back".to_owned(), ""),
        Step::Confirm(_) => ("esc back".to_owned(), "enter confirm"),
        Step::Place { .. } | Step::Providers { .. } | Step::Form { .. } => (
            format!("{} select {sep} esc back", g.arrows),
            "enter continue",
        ),
    };
    let action = if action.is_empty() {
        String::new()
    } else {
        format!("{action} {}", g.enter)
    };
    let room = usize::from(width).saturating_sub(action.chars().count() + 2);
    let hint = if hint.chars().count() > room {
        "esc back".to_owned()
    } else {
        hint
    };
    ends(
        vec![Span::styled(hint, theme.muted)],
        vec![Span::styled(action, theme.accent)],
        width,
    )
}

fn text(content: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    wrap(content, usize::from(width))
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect()
}

pub(super) fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1e9)
}

/// A row of the model list as `(title, description)`.
fn describe(item: &Item, sep: &str) -> (String, String) {
    match item {
        Item::Installed(choice) => {
            let mark = if choice.recommended {
                format!(" {sep} recommended")
            } else {
                String::new()
            };
            let size = choice.size_bytes.map(gigabytes);
            let about = [
                Some("installed".to_owned()),
                Some(server_name(choice.server).to_owned()),
                size,
                choice.warning.clone(),
            ];
            let about: Vec<String> = about.into_iter().flatten().collect();
            (
                format!("{}{mark}", choice.model),
                about.join(&format!(" {sep} ")),
            )
        }
        Item::Download(model) => {
            let mark = if model.recommended {
                format!(" {sep} recommended")
            } else if !Item::usable_download(model) {
                format!(" {sep} won't run here")
            } else {
                String::new()
            };
            (
                format!("{}{mark}", model.name),
                format!(
                    "download {} {sep} {} {sep} {}",
                    gigabytes(model.size_bytes),
                    model.note,
                    model.about
                ),
            )
        }
        Item::Remote(choice) => (
            choice.model.clone(),
            format!("remote {sep} runs in a cloud, not on this machine"),
        ),
    }
}

fn step_lines(
    app: &App,
    setup: &Setup,
    theme: &Theme,
    width: u16,
    room: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let mut lines = Vec::new();
    let heading = |lines: &mut Vec<Line<'static>>, question: &str| {
        let question = fit(question, usize::from(width), g.ellipsis);
        lines.push(Line::styled(question, theme.strong));
    };
    match &setup.step {
        Step::Place { index } => {
            heading(&mut lines, "where should your agents think?");
            let described = room >= 12;
            let spaced = room >= 18;
            for (i, (title, description)) in PLACES.iter().enumerate() {
                let description = if described { description } else { &"" };
                if spaced {
                    lines.push(Line::default());
                }
                lines.extend(theme.choice(i == *index, title, description, width));
            }
            if room >= lines.len() + 3 {
                lines.push(Line::default());
                lines.extend(detected(setup, theme, width));
            }
        }
        Step::Models { index } => {
            heading(&mut lines, "which local model?");
            if setup.discovering {
                let looking = format!("looking{}", g.ellipsis);
                lines.push(Line::styled(looking, theme.muted));
            }
            let installed = setup.items.iter().any(|i| matches!(i, Item::Installed(_)));
            if !setup.discovering && setup.running.is_empty() {
                lines.extend(text(
                    "No local model server is running. Install and start Ollama or LM Studio, \
                     then press r. Ren never installs software.",
                    theme.attention,
                    width,
                ));
            } else if !setup.discovering && !installed {
                lines.extend(text(
                    "No models installed. Downloading is optional; esc offers other ways.",
                    theme.attention,
                    width,
                ));
            }
            let shown = window(
                *index,
                setup.items.len(),
                room.saturating_sub(lines.len() + 1) / 2,
            );
            let hidden = setup.items.len() - shown.len();
            for i in shown {
                let (title, about) = describe(&setup.items[i], g.sep);
                lines.extend(theme.choice(i == *index, &title, &about, width));
            }
            if hidden > 0 {
                let more = format!("{hidden} more {} {} to see", g.sep, g.arrows);
                lines.push(Line::styled(more, theme.muted));
            }
        }
        Step::Providers { index } => {
            heading(&mut lines, "which provider?");
            for (i, (name, _, key, note)) in PROVIDERS.iter().enumerate() {
                let about = format!("key from ${key} {} {note}", g.sep);
                lines.extend(theme.choice(i == *index, name, &about, width));
            }
        }
        Step::Form { values, field } => {
            heading(&mut lines, "connect a model server");
            lines.push(Line::default());
            for (i, (label, value)) in FIELDS.iter().zip(values).enumerate() {
                let room = usize::from(width).saturating_sub(18);
                let skip = value.chars().count().saturating_sub(room);
                let mut shown: String = value.chars().skip(skip).collect();
                if i == *field {
                    shown.push('_');
                }
                let row = format!("{label:<14}{shown}");
                lines.extend(theme.choice(i == *field, &row, "", width));
            }
            lines.push(Line::default());
            lines.extend(text(
                "Prompts and files your agents read are sent to this server. \
                 The key stays in the environment variable.",
                theme.attention,
                width,
            ));
        }
        Step::Offer(model) => {
            heading(&mut lines, &format!("download {}?", model.name));
            lines.push(Line::default());
            let facts = [
                format!("size      {}", gigabytes(model.size_bytes)),
                format!("memory    {}", model.note),
                format!("license   {}", model.license),
                "stored    in Ollama's own model folder".to_owned(),
            ];
            for fact in facts {
                lines.extend(text(&fact, Style::new(), width));
            }
            lines.push(Line::default());
            lines.extend(text(
                "Keep this screen open while it downloads. Cancelling keeps finished parts, \
                 so it can resume.",
                theme.muted,
                width,
            ));
        }
        Step::Downloading { model, progress } => {
            heading(&mut lines, &format!("downloading {}", model.name));
            lines.push(Line::default());
            let done = progress.completed.saturating_mul(100);
            if let Some(percent) = done.checked_div(progress.total) {
                let cells = usize::from(width.min(50));
                let filled = cells * percent.min(100) as usize / 100;
                lines.push(Line::from(vec![
                    Span::styled(g.underline.repeat(filled), theme.accent),
                    Span::styled(g.rule.repeat(cells - filled), theme.border),
                ]));
                let of = format!(
                    "{percent}% {} {} of {}",
                    g.sep,
                    gigabytes(progress.completed),
                    gigabytes(progress.total)
                );
                lines.push(Line::styled(of, theme.muted));
            } else {
                let starting = format!("starting{}", g.ellipsis);
                lines.push(Line::styled(starting, theme.muted));
            }
        }
        Step::Verifying => {
            heading(&mut lines, "checking the model");
            let waiting = format!("Loading a large model can take a few minutes{}", g.ellipsis);
            lines.extend(text(&waiting, theme.muted, width));
        }
        Step::Confirm(report) => {
            heading(&mut lines, "ready?");
            lines.push(Line::default());
            lines.extend(text(&report.settings.describe(), theme.accent, width));
            for finding in &report.findings {
                lines.extend(text(&format!("{} {finding}", g.sep), theme.muted, width));
            }
            let destination = if report.settings.is_local() {
                "Prompts stay on this machine."
            } else {
                "Prompts and files your agents read are sent to that server."
            };
            lines.push(Line::default());
            lines.extend(text(destination, theme.attention, width));
            let folder = format!(
                "Agents can read, not change, {}",
                theme.path(&app.directory)
            );
            lines.extend(text(&folder, Style::new(), width));
        }
        Step::Saving => heading(&mut lines, "saving"),
    }
    lines
}

/// What discovery actually found, as a quiet block under the choices.
fn detected(setup: &Setup, theme: &Theme, width: u16) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let room = usize::from(width).saturating_sub(2);
    let line = |content: String, style: Style| {
        let content = fit(&content, room, g.ellipsis);
        let pad = " ".repeat(room.saturating_sub(Span::raw(content.as_str()).width()));
        Line::styled(format!(" {content}{pad} "), style.patch(theme.surface))
    };
    if setup.discovering {
        let looking = format!("{} looking for local models{}", g.offline, g.ellipsis);
        return vec![line(looking, theme.muted)];
    }
    if setup.running.is_empty() {
        let none = format!("{} no local model server detected", g.offline);
        return vec![line(none, theme.muted)];
    }
    let names: Vec<&str> = setup.running.iter().copied().map(server_name).collect();
    let installed = setup
        .items
        .iter()
        .filter(|i| matches!(i, Item::Installed(_)))
        .count();
    let plural = if installed == 1 { "" } else { "s" };
    let mut lines = vec![
        line(
            format!("{} {} detected", g.online, names.join(" and ")),
            theme.accent,
        ),
        line(format!("{installed} installed model{plural}"), theme.muted),
    ];
    // Only warn when no installed model is free of a problem.
    let troubled = setup.items.iter().find_map(|i| match i {
        Item::Installed(c) => Some(c.warning.as_ref()),
        _ => None,
    });
    let healthy = setup
        .items
        .iter()
        .any(|i| matches!(i, Item::Installed(c) if c.warning.is_none()));
    if let Some(Some(warning)) = troubled
        && !healthy
    {
        lines.push(line(
            format!("Your installed model {warning}."),
            theme.attention,
        ));
    }
    lines
}
