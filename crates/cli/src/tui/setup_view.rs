//! The onboarding screen: header on top, footer at the bottom, columns when there is room.

use super::{
    app::App,
    layout::{centered, inset, introduction, readable, split},
    setup::{
        Cost, FIELDS, Item, PLACES, PROVIDERS, Setup, Step, matching_models, matching_providers,
        names_a_variable, server_name,
    },
    theme::{Figure, Theme, ends, fit, window, wrap},
};
use protocol::{ModelSettings, Price, RemoteModel, ServerKind, SignIn};
use ratatui::{
    Frame,
    layout::{Constraint, Layout},
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

const BACKGROUND: &str = "A small background program, rend, is now running. It keeps working when you \
     close this window. `ren shutdown` stops it.";

pub(super) fn draw(app: &App, setup: &Setup, theme: &Theme, frame: &mut Frame<'_>) {
    let inner = inset(frame.area());
    let width = inner.width;
    let spaced = u16::from(inner.height >= 18);
    let [_, header, top_rule, body, bottom_rule, foot] = Layout::vertical([
        Constraint::Length(spaced),
        Constraint::Length(1),
        Constraint::Length(spaced),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(inner);

    let title = if matches!(setup.step, Step::Folder { .. }) {
        "new folder"
    } else if app.workspace.is_none() {
        "welcome"
    } else {
        "model setup"
    };
    let heading = ends(
        vec![Span::styled("ren.", theme.accent)],
        vec![Span::styled(title, theme.muted)],
        width,
    );
    frame.render_widget(Paragraph::new(heading), header);
    frame.render_widget(Paragraph::new(theme.rule(width)), top_rule);
    frame.render_widget(Paragraph::new(theme.rule(width)), bottom_rule);
    let first = app.workspace.is_none() && !app.exploring;
    frame.render_widget(Paragraph::new(footer(setup, theme, width, first)), foot);

    let pose = app
        .prefs
        .mascot
        .then(|| Figure::Ren(app.pet.frame(app.pet_facts()).0));
    let greeting = "a little home for your agents.";
    let parts = split(body);
    let main = match parts {
        Some((side, main)) => {
            introduction(theme, frame, side, pose, "hey, i'm ren.", greeting);
            readable(main)
        }
        None => readable(body),
    };
    let room = usize::from(main.height);
    let mut lines = Vec::new();
    if parts.is_none()
        && matches!(setup.step, Step::Place { .. })
        && room >= 20
        && let Some(pose) = pose
    {
        lines.extend(theme.hero(pose, "hey, i'm ren.", greeting, main.width));
        lines.push(theme.rule(main.width));
    }
    if let Some(why) = setup.why {
        lines.extend(text(why, theme.attention, main.width));
    }
    if let Some(error) = &setup.error {
        lines.extend(text(error, theme.error, main.width));
    }
    let left = room.saturating_sub(lines.len());
    lines.extend(step_lines(app, setup, theme, main.width, left));
    lines.truncate(room);
    centered(frame, main, lines);
}

/// The main action stays on the right; hints shrink first.
fn footer(setup: &Setup, theme: &Theme, width: u16, first: bool) -> Line<'static> {
    let g = theme.glyphs;
    let sep = g.sep;
    let (hint, action) = match &setup.step {
        Step::Models { .. } => (
            format!(
                "{} select {sep} / search {sep} r rescan {sep} f refresh list",
                g.arrows
            ),
            "enter choose",
        ),
        Step::Offer(_) => ("esc back".to_owned(), "enter download"),
        Step::Downloading { .. } => ("esc cancel download".to_owned(), ""),
        Step::Verifying | Step::Saving => ("esc back".to_owned(), ""),
        Step::Confirm(_) => (
            format!("d details {sep} esc choose another model"),
            "enter start",
        ),
        Step::Folder { .. } => (
            format!("{} select {sep} esc quit", g.arrows),
            "enter continue",
        ),
        Step::Place { .. } if first => (
            format!("{} select {sep} esc quit", g.arrows),
            "enter continue",
        ),
        Step::Hosted { access, .. } if access.server == ServerKind::Chatgpt => (
            format!("type to search {sep} f5 refresh {sep} f8 sign out"),
            "enter choose",
        ),
        Step::Paid { how: true, .. } => ("esc back".to_owned(), "enter check again"),
        Step::Paid { .. } => (
            format!("{} select {sep} esc back", g.arrows),
            "enter continue",
        ),
        Step::Plan { waiting: true, .. } => {
            (format!("c copy the sign-in link {sep} esc cancel"), "")
        }
        Step::Plan { .. } => ("esc back".to_owned(), "enter continue with ChatGPT"),
        Step::Hosted { .. } => (
            format!("type to search {sep} tab free/paid {sep} f5 refresh"),
            "enter choose",
        ),
        Step::Providers { .. } => (format!("type to search {sep} esc back"), "enter continue"),
        Step::Key { .. } => ("esc back".to_owned(), "enter connect"),
        Step::Connecting { .. } => ("esc back".to_owned(), ""),
        Step::Place { .. } | Step::Form { .. } => (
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
        let short = if first && matches!(setup.step, Step::Place { .. }) {
            "esc quit"
        } else {
            "esc back"
        };
        short.to_owned()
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
        Item::Custom => (
            "Another address".to_owned(),
            "another server on this machine or network".to_owned(),
        ),
        Item::Remote(choice) => (
            choice.model.clone(),
            format!("remote {sep} runs in a cloud, not on this machine"),
        ),
    }
}

fn about(item: &Item, theme: &Theme, width: u16) -> Vec<Line<'static>> {
    let facts: Vec<(&str, String)> = match item {
        Item::Installed(c) => vec![
            (
                "download",
                match c.size_bytes {
                    Some(bytes) => format!("done, {} on disk", gigabytes(bytes)),
                    None => "done".to_owned(),
                },
            ),
            (
                "tools",
                match c.tools {
                    Some(true) => "the server says yes; checked before you start",
                    Some(false) => "not supported",
                    None => "unknown until checked",
                }
                .to_owned(),
            ),
            (
                "this machine",
                match (&c.warning, c.loaded, c.recommended) {
                    (Some(warning), ..) => warning.clone(),
                    (None, true, _) => "loaded and ready now".to_owned(),
                    (None, false, true) => {
                        "recommended: tool-capable and fits in memory (estimate)".to_owned()
                    }
                    (None, false, false) => "no known problem".to_owned(),
                },
            ),
            ("served by", server_name(c.server).to_owned()),
        ],
        Item::Download(d) => vec![
            ("download", gigabytes(d.size_bytes)),
            ("memory", format!("{} (estimate)", d.note)),
            ("license", d.license.clone()),
            ("tools", "published as supported, not verified".to_owned()),
            (
                "why",
                if d.recommended {
                    format!("recommended for this machine. {}", d.about)
                } else {
                    d.about.clone()
                },
            ),
        ],
        Item::Remote(_) => vec![(
            "runs",
            "in a cloud through your local server, not on this machine".to_owned(),
        )],
        Item::Custom => vec![(
            "use",
            "another OpenAI-compatible server on this machine or network".to_owned(),
        )],
    };
    facts
        .into_iter()
        .flat_map(|(name, value)| {
            wrap(&value, usize::from(width).saturating_sub(14))
                .into_iter()
                .enumerate()
                .map(move |(n, part)| {
                    let name = if n == 0 { name } else { "" };
                    Line::from(vec![
                        Span::styled(format!("{name:<14}"), theme.muted),
                        Span::raw(part),
                    ])
                })
        })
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
        let question = fit(question, usize::from(width), g.ellipsis);
        lines.push(Line::styled(question, theme.strong));
    };
    match &setup.step {
        Step::Folder { index, known } => {
            heading(&mut lines, "use ren in this folder?");
            lines.extend(text(
                &app.directory.display().to_string(),
                theme.accent,
                width,
            ));
            lines.push(Line::default());
            let model = known.model.describe();
            let reads = if known.model.is_local() {
                "Agents can read the files in it. They stay on this machine.".to_owned()
            } else {
                "Agents can read the files in it. What they read is sent to that server.".to_owned()
            };
            let choices = [
                (format!("Yes, with {model}"), reads),
                (
                    "Yes, with another model".to_owned(),
                    "Pick a model just for this folder.".to_owned(),
                ),
            ];
            for (i, (title, about)) in choices.iter().enumerate() {
                lines.extend(theme.choice(i == *index, title, about, width));
            }
        }
        Step::Place { index } => {
            heading(&mut lines, "where should your agents think?");
            let described = room >= 12;
            let found = detected(setup, theme, width);
            let spaced = room >= PLACES.len() * 3 + 5 + found.len();
            let quick = setup.quickest().map(|choice| {
                format!("{} is installed. Enter checks it and starts.", choice.model)
            });
            for (i, (title, description)) in PLACES.iter().enumerate() {
                let description = match &quick {
                    Some(quick) if i == 0 => quick,
                    _ => *description,
                };
                let description = if described { description } else { "" };
                if spaced {
                    lines.push(Line::default());
                }
                lines.extend(theme.choice(i == *index, title, description, width));
            }
            if app.workspace.is_none() && !app.exploring {
                let running = text(BACKGROUND, theme.muted, width);
                if room > lines.len() + running.len() {
                    lines.push(Line::default());
                }
                lines.extend(running);
            }
            if room >= lines.len() + 3 {
                lines.push(Line::default());
                lines.extend(found);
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
            if let Some(typed) = &setup.search {
                lines.push(search_line(theme, typed));
            }
            let found = setup.shown();
            let chosen = found.get(*index).copied();
            let detail = chosen.map_or_else(Vec::new, |item| about(item, theme, width));
            let spare = room.saturating_sub(lines.len() + detail.len() + 5);
            let shown = window(*index, found.len(), spare.max(3));
            let hidden = found.len() - shown.len();
            let mut group = "";
            for i in shown {
                if found[i].group() != group {
                    group = found[i].group();
                    lines.push(Line::styled(group, theme.muted));
                }
                let (title, _) = describe(found[i], g.sep);
                lines.extend(theme.choice(i == *index, &title, "", width));
            }
            if found.is_empty() {
                lines.push(Line::styled("no model matches", theme.muted));
            }
            if hidden > 0 {
                let more = format!("{hidden} more {} {} to see", g.sep, g.arrows);
                lines.push(Line::styled(more, theme.muted));
            }
            if !detail.is_empty() {
                lines.push(theme.rule(width));
                lines.extend(detail);
            }
        }
        Step::Providers { filter, index } => {
            heading(&mut lines, "which provider?");
            lines.push(search_line(theme, filter));
            let matches = matching_providers(filter);
            if matches.is_empty() {
                lines.push(Line::styled("no provider matches", theme.muted));
            }
            let two = room >= lines.len() + 2 * matches.len();
            let shown = window(
                *index,
                matches.len(),
                room.saturating_sub(lines.len()) / if two { 2 } else { 1 },
            );
            for i in shown {
                let preset = &PROVIDERS[matches[i]];
                let about = if two { preset.note } else { "" };
                lines.extend(theme.choice(i == *index, preset.name, about, width));
            }
        }
        Step::Key { provider, key } => {
            let preset = &PROVIDERS[*provider];
            heading(&mut lines, &format!("connect {}", preset.name));
            lines.push(Line::default());
            let typed = "*".repeat(key.0.chars().count().min(usize::from(width) / 2));
            let row = format!("api key       {typed}_");
            lines.extend(theme.choice(true, &row, "", width));
            let how = format!(
                "Paste it to save it in your keyring. Or press enter to use a key saved \
                 earlier, or ${} if it was set when Ren started.",
                preset.variable
            );
            lines.extend(text(&how, theme.muted, width));
            lines.push(Line::default());
            let host = preset.endpoint.split('/').nth(2).unwrap_or(preset.endpoint);
            let leaves = format!(
                "Using this sends prompts, conversation history and files your agents read to \
                 {host}. It may cost money."
            );
            lines.extend(text(&leaves, theme.attention, width));
        }
        Step::Plan {
            waiting, address, ..
        } => {
            heading(&mut lines, "use your ChatGPT plan");
            lines.push(Line::default());
            if *waiting {
                let now = match address {
                    Some(_) => "Finish signing in in your browser, then come back here.",
                    None => "asking ChatGPT",
                };
                lines.extend(text(now, Style::new(), width));
                if address.is_some() {
                    lines.extend(text(
                        "No browser opened? Press c to copy the link, and open it on this computer.",
                        theme.muted,
                        width,
                    ));
                }
            } else {
                lines.extend(text(
                    "Continue with ChatGPT opens your browser. You sign in on OpenAI's own page; \
                     Ren never sees your password and keeps the sign-in in your keyring.",
                    Style::new(),
                    width,
                ));
                lines.push(Line::default());
                lines.extend(text(
                    "Replies count towards your plan's limits, shared with your other ChatGPT \
                     apps. At the limit Ren stops and tells you; it never switches to a paid key.",
                    theme.muted,
                    width,
                ));
                lines.push(Line::default());
                lines.extend(text(
                    "Using this sends prompts, conversation history and files your agents read to \
                     OpenAI.",
                    theme.attention,
                    width,
                ));
            }
        }
        Step::Paid {
            access,
            list,
            index,
            how,
            ..
        } => {
            let now = list.sign_in.as_ref();
            let paid_by = now.map_or("another paid service", |now| {
                access.server.paid_by(now.kind)
            });
            heading(&mut lines, "this would not use your Claude plan");
            lines.push(Line::default());
            if let Some(now) = now {
                lines.extend(text(&format!("{}.", now.label), theme.attention, width));
                lines.push(Line::default());
            }
            if *how {
                for step in [
                    "Ren never changes how Claude Code signs in. To use your plan:",
                    "1. Quit Ren and run `ren shutdown`.",
                    "2. If ANTHROPIC_API_KEY is set, run `unset ANTHROPIC_API_KEY`.",
                    "3. Run `claude auth login` and sign in with your Claude account.",
                    "4. Start `ren` again from the same terminal.",
                ] {
                    lines.extend(text(step, Style::new(), width));
                }
            } else {
                let paid = format!("Use {paid_by} anyway");
                for (i, (title, about)) in [
                    ("Use my Claude plan instead", "Shows how. Nothing is sent."),
                    (paid.as_str(), "You may pay for every reply."),
                ]
                .into_iter()
                .enumerate()
                {
                    lines.extend(theme.choice(i == *index, title, about, width));
                }
            }
        }
        Step::Connecting { provider } => {
            let name = PROVIDERS[*provider].name;
            heading(&mut lines, &format!("asking {name} for its models"));
        }
        Step::Hosted {
            provider,
            access,
            list,
            filter,
            cost,
            index,
        } => {
            let name = PROVIDERS[*provider].name;
            heading(&mut lines, &format!("which {name} model?"));
            lines.push(search_line(theme, filter));
            let state = if let Some(now) = &list.sign_in {
                format!(
                    "{}. To change that, use {name} itself, then press f5.",
                    now.label
                )
            } else if list.models.iter().any(|m| m.price == Price::Plan) {
                "the models your plan offers".to_owned()
            } else {
                format!(
                    "showing {} {} list from {} {} prices and limits as {name} reports them",
                    cost.label(),
                    g.sep,
                    age(list.fetched_at),
                    g.sep
                )
            };
            lines.extend(text(&state, theme.muted, width));
            let matches = matching_models(list, filter, *cost);
            if matches.is_empty() {
                let unpriced = list.models.iter().all(|m| m.price == Price::Unknown);
                let why = if unpriced && *cost != Cost::All {
                    "This provider's API does not publish prices. Press tab to see all."
                } else {
                    "no model matches"
                };
                lines.extend(text(why, theme.attention, width));
            }
            let shown = window(
                *index,
                matches.len(),
                room.saturating_sub(lines.len() + 1) / 2,
            );
            let hidden = matches.len() - shown.len();
            for i in shown {
                let model = matches[i];
                let name = model.name.as_deref().unwrap_or(&model.id);
                lines.extend(theme.choice(
                    i == *index,
                    name,
                    &facts(model, access.server, g.sep),
                    width,
                ));
            }
            if hidden > 0 {
                let more = format!("{hidden} more {} {} to see", g.sep, g.arrows);
                lines.push(Line::styled(more, theme.muted));
            }
        }
        Step::Form { values, field } => {
            heading(&mut lines, "connect a model server");
            lines.push(Line::default());
            for (i, (label, value)) in FIELDS.iter().zip(values).enumerate() {
                let room = usize::from(width).saturating_sub(18);
                let skip = value.chars().count().saturating_sub(room);
                let hidden = i == 2 && !names_a_variable(value);
                let mut shown: String = match hidden {
                    true => "*".repeat(value.chars().count().min(room)),
                    false => value.chars().skip(skip).collect(),
                };
                if i == *field {
                    shown.push('_');
                }
                let row = format!("{label:<14}{shown}");
                lines.extend(theme.choice(i == *field, &row, "", width));
            }
            lines.push(Line::default());
            lines.extend(text(
                "Example: https://models.example/v1, then the model's name, then MODEL_KEY. \
                 Leave the last one empty if the server needs no key.",
                theme.muted,
                width,
            ));
            lines.push(Line::default());
            lines.extend(text(
                "A server elsewhere receives prompts, history and files your agents read. \
                 The key is read from the environment variable you name; never paste it here.",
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
            let model = match &report.settings {
                ModelSettings::OpenaiCompatible { name, .. } => name.as_str().to_owned(),
                ModelSettings::Mock { .. } => report.settings.describe(),
            };
            let (provider, privacy, memory) = if report.settings.is_local() {
                (
                    "this computer".to_owned(),
                    "What you write stays on this computer.",
                    "remembers finished tasks; learning by itself is off",
                )
            } else if report.settings.uses_plan() {
                (
                    "your ChatGPT plan, within its limits".to_owned(),
                    "What you write and the files your agents read are sent to OpenAI.",
                    "remembers finished tasks; learning by itself is off",
                )
            } else {
                (
                    runs_on(&report.settings),
                    "What you write and the files your agents read are sent there.",
                    "remembers finished tasks; learning by itself is off",
                )
            };
            let rows = [
                ("model", model.clone()),
                ("runs on", provider),
                ("folder", theme.path(&app.directory)),
                (
                    "agents may",
                    "read this folder, and ask before changing a file".to_owned(),
                ),
                ("privacy", privacy.to_owned()),
                ("memory", memory.to_owned()),
            ];
            for (name, value) in rows {
                for (n, part) in wrap(&value, usize::from(width).saturating_sub(12))
                    .into_iter()
                    .enumerate()
                {
                    let name = if n == 0 { name } else { "" };
                    lines.push(Line::from(vec![
                        Span::styled(format!("{name:<12}"), theme.muted),
                        Span::raw(part),
                    ]));
                }
            }
            if setup.details {
                lines.push(Line::default());
                lines.extend(text(&report.settings.describe(), theme.muted, width));
                for finding in &report.findings {
                    lines.extend(text(&format!("{} {finding}", g.sep), theme.muted, width));
                }
            }
        }
        Step::Saving => heading(&mut lines, "saving"),
    }
    lines
}

fn runs_on(model: &ModelSettings) -> String {
    match model {
        ModelSettings::OpenaiCompatible {
            server,
            sign_in: Some(kind),
            ..
        } if let Some(app) = server.app() => {
            let cost = match kind {
                SignIn::Plan => "replies count towards its limits, shared with your other use",
                SignIn::ApiKey | SignIn::Other => "you may pay for every reply",
            };
            format!("{app}, on {}: {cost}", server.paid_by(*kind))
        }
        ModelSettings::OpenaiCompatible { endpoint, .. } => format!(
            "online at {}, which may charge you",
            endpoint.url().host_str().unwrap_or_default()
        ),
        ModelSettings::Mock { .. } => "a script, not a model".to_owned(),
    }
}

fn search_line(theme: &Theme, filter: &str) -> Line<'static> {
    Line::styled(format!("search  {filter}_"), theme.accent)
}

/// How long ago a list was fetched.
fn age(fetched_at: u64) -> String {
    let now = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |t| t.as_millis() as u64);
    match now.saturating_sub(fetched_at) / 60_000 {
        0 => "just now".to_owned(),
        minutes @ 1..60 => format!("{minutes}m ago"),
        minutes @ 60..1440 => format!("{}h ago", minutes / 60),
        minutes => format!("{}d ago", minutes / 1440),
    }
}

/// Price, context and tool support, saying so where the provider is silent.
fn facts(model: &RemoteModel, server: ServerKind, sep: &str) -> String {
    if model.price == Price::Plan {
        return format!("part of {}", server.paid_by(SignIn::Plan));
    }
    let dollars = |micro: u64| micro as f64 / 1e6;
    let price = match model.price {
        Price::Free | Price::Plan => "free".to_owned(),
        Price::Paid { input, output } => {
            format!("${:.2}/${:.2} per M", dollars(input), dollars(output))
        }
        Price::Unknown => "price not published".to_owned(),
    };
    let context = model.context_tokens.map_or_else(
        || "context ?".to_owned(),
        |n| format!("{}k context", n / 1000),
    );
    let tools = match model.tools {
        Some(true) => "tools",
        Some(false) => "no tools",
        None => "tools ?",
    };
    format!("{price} {sep} {context} {sep} {tools}")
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
