//! Small panels over the workspace, each only as large as its content.

use super::{
    app::{App, Overlay, matching_actions, unfinished},
    theme::{Theme, fit, window, wrap},
};
use crate::output::run_line;
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::{Clear, Paragraph},
};

const WIDTH: u16 = 68;
const KEYS: [(&str, &str); 11] = [
    ("enter", "send or open"),
    ("alt+enter", "new line"),
    ("@", "pick an agent"),
    ("/  ctrl+k", "actions"),
    ("\\@  \\/", "send a literal @ or /"),
    ("tab", "next view"),
    ("pgup pgdn", "scroll"),
    ("ctrl+o", "show or fold tool steps"),
    ("esc", "close"),
    ("ctrl+c", "cancel the shown task"),
    ("ctrl+d", "detach; work keeps running"),
];

pub(super) fn draw(app: &App, open: &Overlay, theme: &Theme, frame: &mut Frame<'_>) {
    let screen = frame.area();
    let width = screen.width.saturating_sub(4).clamp(1, WIDTH);
    let inner = usize::from(width.saturating_sub(4));
    // Rows left for content after the border and the title.
    let room = usize::from(screen.height.saturating_sub(5)).max(1);
    let row = |selected: bool, text: String| {
        let text = fit(&text, inner.saturating_sub(2), theme.glyphs.ellipsis);
        let pad = " ".repeat(inner.saturating_sub(2 + Span::raw(text.as_str()).width()));
        let (mark, style) = if selected {
            (theme.glyphs.pointer, theme.accent.patch(theme.selected))
        } else {
            (" ", Style::new())
        };
        Line::styled(format!("{mark} {text}{pad}"), style)
    };
    let prose = |text: &str| -> Vec<Line<'static>> {
        wrap(text, inner).into_iter().map(Line::from).collect()
    };
    let muted = |text: &str| Line::styled(fit(text, inner, theme.glyphs.ellipsis), theme.muted);

    let (title, lines): (&str, Vec<Line<'static>>) = match open {
        // Drawn as its own screen.
        Overlay::Setup(_) => return,
        Overlay::Help => (
            "keys",
            KEYS.iter()
                .map(|(key, action)| {
                    Line::from(vec![
                        Span::styled(format!("{key:<12}"), theme.accent),
                        Span::styled(*action, theme.muted),
                    ])
                })
                .collect(),
        ),
        Overlay::AgentPicker { filter, index } => {
            let matches = app.picker_matches(filter);
            let mut lines = vec![Line::styled(format!("@{filter}"), theme.accent)];
            if matches.is_empty() {
                lines.push(muted("no agent matches"));
            }
            let shown = window(*index, matches.len(), room.saturating_sub(1));
            lines.extend(shown.map(|i| {
                let agent = matches[i];
                row(i == *index, format!("{:<12} {}", agent.name, agent.purpose))
            }));
            ("switch agent", lines)
        }
        Overlay::Palette { input, index } => {
            let matches = matching_actions(input);
            let mut lines = vec![Line::styled(format!("/{input}"), theme.accent)];
            if matches.is_empty() {
                lines.push(muted("no action matches"));
            }
            let shown = window(*index, matches.len(), room.saturating_sub(1));
            lines.extend(shown.map(|i| {
                let (name, description) = matches[i];
                row(i == *index, format!("{name:<14}{description}"))
            }));
            ("actions", lines)
        }
        Overlay::NewAgent(form) => {
            let field = |active: bool, name: &str, value: &str| {
                // Long values scroll so the end being typed stays visible.
                let room = inner.saturating_sub(12);
                let skip = value.chars().count().saturating_sub(room);
                let value: String = value.chars().skip(skip).collect();
                row(active, format!("{name:<9}{value}"))
            };
            let mut lines = vec![
                field(!form.on_purpose, "name", &form.name),
                field(form.on_purpose, "purpose", &form.purpose),
                Line::default(),
                muted("workspace model, own conversation, read-only"),
                muted("enter create    esc back"),
            ];
            if let Some(error) = &form.error {
                lines.extend(
                    wrap(error, inner)
                        .into_iter()
                        .map(|l| Line::styled(l, theme.error)),
                );
            }
            ("new agent", lines)
        }
        Overlay::Settings { index } => {
            let on = |value: bool| if value { "on" } else { "off" };
            let prefs = app.prefs;
            let model = app
                .workspace
                .as_ref()
                .map_or_else(|| "not set up".to_owned(), |w| w.model.describe());
            let rows = [
                ("theme", prefs.theme.label().to_owned()),
                ("mascot", on(prefs.mascot).to_owned()),
                ("animations", on(prefs.motion).to_owned()),
                ("vim j/k", on(prefs.vim).to_owned()),
                ("keys", "show all shortcuts".to_owned()),
                ("provider", model),
            ];
            let mut lines: Vec<Line<'static>> = rows
                .into_iter()
                .enumerate()
                .map(|(i, (name, value))| row(i == *index, format!("{name:<13}{value}")))
                .collect();
            lines.push(Line::default());
            if let Some(workspace) = &app.workspace {
                let folder = format!("workspace    {} (read-only)", theme.path(&workspace.root));
                lines.push(muted(&folder));
                let privacy = if workspace.model.is_local() {
                    "privacy      prompts stay on this machine"
                } else {
                    "privacy      prompts and files read go to the provider"
                };
                lines.push(muted(privacy));
            }
            lines.push(muted("enter change    esc close"));
            ("settings", lines)
        }
        Overlay::Status(status) => ("status", status.iter().flat_map(|l| prose(l)).collect()),
        Overlay::ConfirmShutdown => {
            let working = app.runs.iter().filter(|r| unfinished(r.status)).count();
            let mut lines = prose(&format!(
                "Stop the background daemon?\n\nUnfinished tasks in this workspace: {working}\n\
                 Unfinished work pauses and resumes the next time you open ren."
            ));
            lines.push(Line::default());
            lines.push(muted("enter stop    esc back"));
            ("shutdown", lines)
        }
        Overlay::History { index } => {
            let mut lines: Vec<Line<'static>> = window(*index, app.runs.len(), room)
                .map(|i| row(i == *index, run_line(&app.runs[i])))
                .collect();
            if lines.is_empty() {
                lines.push(muted("no tasks yet"));
            }
            ("history", lines)
        }
        Overlay::Task { run, scroll } => {
            let answer = run.result.as_deref().or(run.error.as_deref());
            let lines = prose(&format!(
                "@{} {} {}\n\n{} {}\n\n{}",
                run.agent,
                theme.glyphs.sep,
                run.status.as_str(),
                theme.glyphs.pointer,
                run.input,
                answer.unwrap_or_default()
            ));
            let last = lines.len().saturating_sub(1);
            let skip = usize::from(*scroll).min(last);
            ("task", lines.into_iter().skip(skip).collect())
        }
    };

    let height = (lines.len() as u16 + 3).min(screen.height);
    let area = Rect::new(
        (screen.width.saturating_sub(width)) / 2,
        (screen.height - height) / 2,
        width,
        height,
    );
    frame.render_widget(Clear, area);
    let inside = theme.panel(frame, area, theme.base.patch(theme.surface));
    let mut content = vec![Line::styled(title.to_owned(), theme.muted)];
    content.extend(lines);
    frame.render_widget(Paragraph::new(content), inside);
}
