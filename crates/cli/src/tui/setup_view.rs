//! The onboarding screen: one centered card, only as tall as the current step needs.

use super::{
    app::App,
    setup::{FIELDS, PLACES, PROVIDERS, Setup, Step, server_name},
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

const WIDTH: u16 = 76;

pub(super) fn draw(app: &App, setup: &Setup, theme: &Theme, frame: &mut Frame<'_>) {
    let screen = frame.area();
    let area = column(screen, WIDTH);
    let framed = area.width >= 40 && area.height >= 16;
    let width = area.width.saturating_sub(if framed { 4 } else { 2 });
    let available = usize::from(area.height.saturating_sub(if framed { 2 } else { 0 }));

    let g = theme.glyphs;
    let title = if app.workspace.is_none() {
        "first launch"
    } else {
        "settings"
    };
    let header = ends(
        vec![Span::styled("ren.", theme.accent)],
        vec![Span::styled(title, theme.muted)],
        width,
    );
    let action = match &setup.step {
        Step::Verifying | Step::Saving => "",
        Step::Confirm(_) => "enter confirm",
        _ => "enter continue",
    };
    // In narrow terminals the secondary hint shrinks so the main action stays.
    let listed = matches!(
        setup.step,
        Step::Place { .. } | Step::Models { .. } | Step::Providers { .. } | Step::Form { .. }
    );
    let arrows = if listed && width >= 46 {
        format!("{} select {} esc back", g.arrows, g.sep)
    } else {
        "esc back".to_owned()
    };
    let footer = ends(
        vec![Span::styled(arrows, theme.muted)],
        vec![Span::styled(format!("{action} {}", g.enter), theme.accent)],
        width,
    );

    // Header and footer are fixed; the step gets what remains.
    let room = available.saturating_sub(4);
    let mut body = Vec::new();
    if let Step::Place { .. } = setup.step
        && room >= 18
    {
        let pose = app.pet.frame(app.pet_facts()).0;
        let greeting = "a little home for your agents.";
        body.extend(theme.hero(pose, "hey, i'm ren.", greeting, width));
        body.push(Line::default());
        body.push(theme.rule(width));
    }
    if let Some(error) = &setup.error {
        body.extend(text(error, theme.error, width));
    }
    let left = room.saturating_sub(body.len());
    let step = step_lines(app, setup, theme, width, left);
    // Breathing room around a step, when the terminal has it to spare.
    let spare = !matches!(setup.step, Step::Place { .. }) && step.len() + body.len() + 2 <= room;
    if spare {
        body.push(Line::default());
    }
    body.extend(step);
    if spare {
        body.push(Line::default());
    }
    body.truncate(room);

    let mut lines = vec![header];
    lines.extend(body);
    lines.push(theme.rule(width));
    lines.push(footer);

    let content = lines.len() as u16;
    let height = (content + if framed { 2 } else { 0 }).min(area.height);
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
    frame.render_widget(Paragraph::new(lines), inner);
}

fn text(content: &str, style: Style, width: u16) -> Vec<Line<'static>> {
    wrap(content, usize::from(width))
        .into_iter()
        .map(|line| Line::styled(line, style))
        .collect()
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
        lines.push(Line::styled(question.to_owned(), theme.strong));
    };
    match &setup.step {
        Step::Place { index } => {
            heading(&mut lines, "where should your agents think?");
            let described = room >= 10;
            let spaced = room >= 15;
            for (i, (title, description)) in PLACES.iter().enumerate() {
                let description = if described { description } else { &"" };
                if spaced {
                    lines.push(Line::default());
                }
                lines.extend(theme.choice(i == *index, title, description, width));
            }
            if room >= lines.len() + 4 {
                lines.push(Line::default());
                lines.extend(detected(setup, theme, width));
            }
        }
        Step::Models { index } => {
            heading(&mut lines, "which local model?");
            if setup.discovering {
                let looking = format!("looking for local servers{}", g.ellipsis);
                lines.push(Line::styled(looking, theme.muted));
            } else if setup.local.is_empty() {
                lines.extend(text(
                    "No local models found. Start Ollama or LM Studio with a model installed, \
                     then press r. Ren never downloads models.",
                    theme.attention,
                    width,
                ));
            }
            let warning = setup.local.get(*index).and_then(|c| c.warning.as_deref());
            let reserved = lines.len() + warning.map_or(0, |_| 2);
            for i in window(*index, setup.local.len(), room.saturating_sub(reserved) / 2) {
                let choice = &setup.local[i];
                let mut about = server_name(choice.server).to_owned();
                if choice.recommended {
                    about = format!("{about} {} recommended", g.sep);
                }
                lines.extend(theme.choice(i == *index, &choice.model, &about, width));
            }
            if let Some(warning) = warning {
                let warning = format!("This model {warning}.");
                lines.extend(text(&warning, theme.attention, width));
            }
        }
        Step::Providers { index } => {
            heading(&mut lines, "which provider?");
            for (i, (name, endpoint, key)) in PROVIDERS.iter().enumerate() {
                let about = format!("{endpoint} {} key from ${key}", g.sep);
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
    let Some(first) = setup.local.first() else {
        let none = format!("{} no local model server detected", g.offline);
        return vec![line(none, theme.muted)];
    };
    let count = setup.local.len();
    let plural = if count == 1 { "" } else { "s" };
    let shown = setup.local.iter().find(|c| c.recommended).unwrap_or(first);
    let mut lines = vec![
        line(
            format!("{} {} detected", g.online, server_name(shown.server)),
            theme.accent,
        ),
        line(
            format!("{count} installed model{plural} {} {}", g.sep, shown.model),
            theme.muted,
        ),
    ];
    // Only warn when no model is free of the problem.
    if setup.local.iter().all(|c| c.warning.is_some())
        && let Some(warning) = &shown.warning
    {
        lines.push(line(format!("This model {warning}."), theme.attention));
    }
    lines
}
