use crate::when;

use super::{
    app::{App, Click, elapsed},
    kit,
    memory::{KINDS, MODES, MemoryPage, Mode, Purpose, ago, scope, who},
    memory_map,
    theme::{Figure, Theme, fit, window, wrap},
};
use protocol::{
    MemoryDetail, MemoryKind, MemoryStatus, MemoryView, Timestamp, Urgency, state::RunState,
};
use ratatui::{
    Frame,
    crossterm::event::KeyCode,
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};

pub(super) const LIMIT: usize = 100;
const SPLIT_AT: u16 = 84;
const RAIL: u16 = 36;
const COLUMN: u16 = 100;
const SHORTEST_TITLE: usize = 12;

pub(super) fn title(content: &str) -> &str {
    let first = content.lines().next().unwrap_or_default().trim();
    let first = first.strip_prefix("Asked: ").unwrap_or(first);
    let end = [". ", ": ", "; ", ", and "]
        .iter()
        .filter_map(|mark| first.find(mark))
        .filter(|at| *at >= SHORTEST_TITLE)
        .min()
        .unwrap_or(first.len());
    first[..end].trim_end_matches(['.', ':', ';'])
}

fn connection(line: &str) -> Option<String> {
    let mut parts = line.strip_prefix("graph: ")?.split('|').map(str::trim);
    let (subject, predicate, object) = (parts.next()?, parts.next()?, parts.next()?);
    let label = |name: &str| {
        name.split_once('=')
            .map_or(name, |(_, label)| label)
            .to_owned()
    };
    Some(format!(
        "{} {} {}",
        label(subject),
        predicate.replace('_', " "),
        label(object)
    ))
}

fn readable(content: &str) -> String {
    let lines = content.lines().map(|line| {
        connection(line).map_or_else(|| line.to_owned(), |said| format!("connects {said}"))
    });
    lines.collect::<Vec<_>>().join("\n")
}

fn headline(content: &str, width: usize, ellipsis: &str) -> String {
    if let Some(said) = content.lines().next().and_then(connection) {
        return fit(&said, width, ellipsis);
    }
    let title = title(content);
    let cut = fit(title, width, ellipsis);
    match cut.strip_suffix(ellipsis) {
        Some(kept) if cut != title => match kept.rsplit_once(' ') {
            Some((words, _)) if words.chars().count() * 2 >= width => {
                format!("{words}{ellipsis}")
            }
            _ => cut,
        },
        _ => cut,
    }
}

fn named(kind: MemoryKind) -> &'static str {
    match kind {
        MemoryKind::Experience => "experience",
        MemoryKind::Fact => "knowledge",
        MemoryKind::Method => "method",
    }
}

fn since(then: Timestamp) -> String {
    ago(elapsed(then))
}

pub(super) fn draw(app: &App, theme: &Theme, frame: &mut Frame<'_>, body: Rect) -> Vec<u16> {
    let page = &app.memory;
    let wide = body.width >= SPLIT_AT;
    page.wide.set(wide);
    let top = u16::from(body.height >= 12);
    let padded = |area: Rect| Rect::new(area.x, area.y + top, area.width, area.height - top);
    if !wide {
        let area = padded(body);
        let writing = matches!(&page.typing, Some((purpose, _)) if *purpose != Purpose::Search);
        if page.open.is_some() || page.graph_focused() || writing {
            detail(app, theme, frame, area);
        } else if empty(page) && page.typing.is_none() {
            introduction(app, theme, frame, area);
        } else {
            list(theme, page, frame, area);
        }
        return Vec::new();
    }
    let split = kit::split_rail(theme, frame, body, RAIL);
    list(theme, page, frame, padded(split.rail));
    let mut main = padded(split.main);
    main.width = main.width.min(COLUMN);
    if empty(page) && page.typing.is_none() && page.open.is_none() {
        introduction(app, theme, frame, main);
    } else {
        detail(app, theme, frame, main);
    }
    vec![split.joint]
}

fn empty(page: &MemoryPage) -> bool {
    page.loaded
        .as_ref()
        .is_some_and(|l| l.notes.is_empty() && l.changes.is_empty() && l.query.is_empty())
}

fn introduction(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    if app.prefs.mascot && usize::from(area.height) >= theme.creature_rows() + 9 {
        let pose = app.pet.frame(app.pet_facts()).0;
        lines.extend(theme.figure(Figure::Ren(pose)));
        let rows = theme.creature_rows() as u16;
        theme.seat(Rect::new(area.x, area.y, super::view::CAT, rows), area);
        lines.push(Line::default());
    }
    lines.push(Line::styled("Nothing remembered yet.", theme.strong));
    let about = "Finished tasks are saved as experiences. Facts and methods appear as you work.";
    lines.extend(
        wrap(about, width)
            .into_iter()
            .map(|l| Line::styled(l, theme.muted)),
    );
    lines.push(Line::default());
    lines.push(Line::from(vec![
        Span::styled("a  ", theme.accent),
        Span::raw("write something down"),
    ]));
    lines.push(Line::default());
    for (kind, about) in [
        (MemoryKind::Fact, "something true about the project"),
        (MemoryKind::Method, "how to do something here"),
        (MemoryKind::Experience, "what happened in a task"),
    ] {
        let (glyph, style) = kit::kind(theme, kind);
        lines.push(Line::from(vec![
            Span::styled(format!("{glyph} {:<12}", named(kind)), style),
            Span::styled(about, theme.muted),
        ]));
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn filters(theme: &Theme, page: &MemoryPage, width: usize) -> Line<'static> {
    let notes = page.loaded.as_ref().map(|l| l.notes.as_slice());
    let count = |kind: Option<MemoryKind>| {
        let found = notes.map_or(0, |notes| {
            notes
                .iter()
                .filter(|n| kind.is_none_or(|k| n.kind == k))
                .count()
        });
        let more = if notes.is_some_and(|n| n.len() >= LIMIT) {
            "+"
        } else {
            ""
        };
        format!("{found}{more}")
    };
    let mut spans = vec![Span::raw("  ")];
    let mut used = 2;
    for (index, (name, kind)) in KINDS.into_iter().enumerate() {
        let (label, tone) = match kind {
            None => (format!("{name} {}", count(None)), theme.muted),
            Some(of) => {
                let (glyph, tone) = kit::kind(theme, of);
                (format!("{glyph} {}", count(kind)), tone)
            }
        };
        let style = if index == page.kind {
            tone.patch(theme.selected)
        } else {
            tone
        };
        used += label.chars().count() + 3;
        if used > width + 3 {
            break;
        }
        spans.push(Span::styled(format!(" {label} "), style));
        spans.push(Span::raw(" "));
    }
    Line::from(spans)
}

fn summary(theme: &Theme, page: &MemoryPage, width: usize) -> Option<Line<'static>> {
    let g = theme.glyphs;
    let loaded = page.loaded.as_ref()?;
    let view = &loaded.learning;
    let proposals = loaded
        .notes
        .iter()
        .filter(|n| n.status == MemoryStatus::Proposed)
        .count();
    let learning = view.mode != protocol::LearningMode::Off;
    let parts = [
        (proposals > 0).then(|| format!("{} {proposals} to review", g.alert)),
        (learning && view.review_first).then(|| "dream y n".to_owned()),
        (learning && view.dreaming).then(|| "dreaming D stops".to_owned()),
        view.last_error
            .as_deref()
            .map(|problem| format!("problem: {}", fit(problem, width / 2, g.ellipsis))),
        Some(format!("learning {}", view.mode.as_str())),
    ];
    let style = if proposals > 0 || view.last_error.is_some() {
        theme.attention
    } else {
        theme.muted
    };
    let text = parts
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(&format!(" {} ", g.sep));
    Some(Line::styled(
        fit(&format!("  {text}"), width, g.ellipsis),
        style,
    ))
}

fn list(theme: &Theme, page: &MemoryPage, frame: &mut Frame<'_>, area: Rect) {
    let g = theme.glyphs;
    let width = usize::from(area.width);
    let mut head = Vec::new();
    match &page.typing {
        Some((Purpose::Search, text)) => head.push(Line::from(vec![
            Span::styled("search ", theme.accent),
            Span::styled(fit(text, width.saturating_sub(7), g.ellipsis), theme.strong),
        ])),
        _ if !page.query.is_empty() => {
            let shown = format!("  matching \"{}\" {} esc shows all", page.query, g.sep);
            head.push(Line::styled(fit(&shown, width, g.ellipsis), theme.muted));
        }
        _ => head.push(Line::styled("  / search notes", theme.muted)),
    }
    head.push(Line::default());
    if page.mode != Mode::Changes {
        head.push(filters(theme, page, width));
        let owner = match &page.owner {
            None => "everyone".to_owned(),
            Some(owner) => scope(owner.as_ref()),
        };
        let shown = format!("  {} {} {owner}", KINDS[page.kind].0, g.sep);
        head.push(Line::styled(fit(&shown, width, g.ellipsis), theme.muted));
    }
    head.push(Line::default());

    let mut foot = Vec::new();
    if let Some(loaded) = &page.loaded {
        let proposals = loaded
            .notes
            .iter()
            .filter(|n| n.status == MemoryStatus::Proposed)
            .count();
        if proposals > 0 {
            let text = format!("  {} {proposals} to review", g.alert);
            foot.push(Line::styled(text, theme.attention));
        }
    }
    let mut modes = vec![Span::raw("  ")];
    for (mode, name) in MODES {
        let name = if mode == Mode::Connections && width < 34 {
            "links"
        } else {
            name
        };
        let style = if mode == page.mode {
            theme.accent
        } else {
            theme.muted
        };
        modes.push(Span::styled(name, style));
        modes.push(Span::raw("  "));
    }
    let mode_row = foot.len();
    foot.push(Line::from(modes));
    if let Some(view) = page.loaded.as_ref().map(|l| &l.learning) {
        let text = format!("  learning {} {} l switches", view.mode.as_str(), g.sep);
        foot.push(Line::styled(fit(&text, width, g.ellipsis), theme.muted));
        let cost = match (view.hosted, view.mode) {
            (_, protocol::LearningMode::Off) => None,
            (false, _) => None,
            (true, protocol::LearningMode::Auto) => Some("  auto skips hosted models".to_owned()),
            (true, _) => Some(format!(
                "  tokens today {}/{}",
                view.used_today, view.daily_limit
            )),
        };
        if view.mode != protocol::LearningMode::Off {
            let (keys, told) = if view.review_first {
                ("y n", "  review to dream more".to_owned())
            } else if view.dreaming {
                ("D stops", "  deep dreaming".to_owned())
            } else {
                let told = match view.last_dream {
                    Some(at) => {
                        format!("  dreamed {}", since(at))
                    }
                    None => "  not dreamed yet".to_owned(),
                };
                ("d dreams", told)
            };
            let text = format!("{told} {} {keys}", g.sep);
            foot.push(Line::styled(fit(&text, width, g.ellipsis), theme.muted));
        }
        if let Some(cost) = cost {
            foot.push(Line::styled(fit(&cost, width, g.ellipsis), theme.muted));
        }
        let waiting = match view.pending {
            0 => None,
            _ if !view.agents.is_empty() => {
                let names: Vec<_> = view.agents.iter().map(|a| format!("@{a}")).collect();
                Some(format!("  waiting: {}", names.join(" ")))
            }
            n => Some(format!("  waiting: {n}")),
        };
        if let Some(text) = waiting {
            foot.push(Line::styled(fit(&text, width, g.ellipsis), theme.muted));
        }
        if view.connection_proposals > 0 {
            let text = format!(
                "  Suggested connections to review · {}",
                view.connection_proposals
            );
            foot.push(Line::styled(fit(&text, width, g.ellipsis), theme.attention));
        }
        if let Some(problem) = view.last_error.as_deref() {
            let problem = format!("learning had a problem: {problem}");
            foot.extend(
                wrap(&problem, width.saturating_sub(2))
                    .into_iter()
                    .take(3)
                    .map(|part| Line::styled(format!("  {part}"), theme.attention)),
            );
        }
    }

    let height = usize::from(area.height);
    if height < head.len() + foot.len() + 3 {
        foot.truncate(mode_row + 1);
        foot.drain(..mode_row);
        head.retain(|line| line.width() > 0);
        foot.extend(summary(theme, page, width));
    }
    let room = height.saturating_sub(head.len() + foot.len() + 1);
    let rows = rows(theme, page, width, (room / 3).max(1));
    let first_row = head.len();
    let count = if page.mode == Mode::Changes {
        page.loaded.as_ref().map_or(0, |l| l.changes.len())
    } else {
        page.notes().len()
    };
    let shown = window(page.index, count, (room / 3).max(1));
    for (offset, at) in shown.enumerate() {
        let y = area.y + (first_row + offset * 3) as u16;
        if y + 1 < area.bottom() && !page.graph_focused() {
            theme.target(Rect::new(area.x, y, area.width, 2), Click::Row(at));
        }
    }
    let mut lines = head;
    lines.extend(rows);
    let spare = height.saturating_sub(lines.len() + foot.len());
    lines.extend(std::iter::repeat_n(Line::default(), spare));
    lines.truncate(height.saturating_sub(foot.len()));
    let foot_len = foot.len();
    lines.extend(foot);
    let mode_y = area.y + (height.saturating_sub(foot_len) + mode_row) as u16;
    let mut at = area.x + 2;
    for (n, (_, name)) in MODES.iter().enumerate() {
        let name = if n == 2 && width < 34 { "links" } else { name };
        if mode_y < area.bottom() {
            theme.target(Rect::new(at, mode_y, name.len() as u16, 1), Click::Mode(n));
        }
        at += name.len() as u16 + 2;
    }
    frame.render_widget(Paragraph::new(lines), area);
}

fn rows(theme: &Theme, page: &MemoryPage, width: usize, room: usize) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let quiet = |text: &str| {
        wrap(text, width.saturating_sub(2))
            .into_iter()
            .map(|line| Line::styled(format!("  {line}"), theme.muted))
            .collect::<Vec<_>>()
    };
    let Some(loaded) = &page.loaded else {
        return quiet("asking the daemon");
    };
    let entry = |chosen: bool, glyph: Span<'static>, text: &str, about: Vec<Span<'static>>| {
        let title = if chosen { theme.accent } else { theme.strong };
        let head = vec![
            glyph,
            Span::styled(headline(text, width.saturating_sub(5), g.ellipsis), title),
        ];
        let mut below = vec![Span::raw("  ")];
        below.extend(about);
        [
            kit::row(theme, chosen, head, width),
            kit::row(theme, chosen, below, width),
            Line::default(),
        ]
    };
    let mut lines = Vec::new();
    if page.mode != Mode::Changes {
        let notes = page.notes();
        if notes.is_empty() {
            let narrowed = !page.query.is_empty() || page.kind != 0 || page.owner.is_some();
            return quiet(if narrowed {
                "No match, esc shows all."
            } else {
                "No notes yet."
            });
        }
        for at in window(page.index, notes.len(), room) {
            let note = notes[at];
            let (glyph, style) = kit::kind(theme, note.kind);
            let mut about = Vec::new();
            if note.status != MemoryStatus::Current {
                about.push(Span::styled(
                    format!("{} needs review {} ", g.alert, g.sep),
                    theme.attention,
                ));
            }
            if note.stale {
                about.push(Span::styled(
                    format!("{} source changed {} ", g.alert, g.sep),
                    theme.attention,
                ));
            }
            about.push(Span::styled(
                format!(
                    "{} {} {}",
                    scope(note.owner.as_ref()),
                    g.sep,
                    since(note.updated_at)
                ),
                theme.muted,
            ));
            if note.urgency != Urgency::Knowledge {
                about.push(Span::styled(
                    format!(" {} {}", g.sep, note.urgency.as_str()),
                    theme.attention,
                ));
            }
            if note.content.lines().any(|line| line.starts_with("graph: ")) {
                about.push(Span::styled(format!(" {} connections", g.sep), theme.muted));
            }
            lines.extend(entry(
                at == page.index,
                Span::styled(format!("{glyph} "), style),
                &note.content,
                about,
            ));
        }
        return lines;
    }
    if loaded.changes.is_empty() {
        return quiet("No knowledge has been added or changed yet.");
    }
    for at in window(page.index, loaded.changes.len(), room) {
        let change = &loaded.changes[at];
        let revision = &change.revision;
        let forgotten = change.status == MemoryStatus::Forgotten;
        let (mark, verb, tone) = match &change.previous {
            _ if forgotten => ("-", "forgotten", theme.error),
            None if change.status == MemoryStatus::Proposed => ("?", "proposed", theme.attention),
            None => ("+", "added", theme.accent),
            Some(old) if *old != revision.content => ("~", "corrected", theme.attention),
            Some(_) => ("~", "settings changed", theme.muted),
        };
        let text = if forgotten {
            "something was forgotten"
        } else {
            &revision.content
        };
        let about = vec![Span::styled(
            format!(
                "{verb} by {} {} {}",
                who(revision.author),
                g.sep,
                since(revision.recorded_at)
            ),
            theme.muted,
        )];
        lines.extend(entry(
            at == page.index,
            Span::styled(format!("{mark} "), tone),
            text,
            about,
        ));
    }
    lines
}

fn detail(app: &App, theme: &Theme, frame: &mut Frame<'_>, area: Rect) {
    let page = &app.memory;
    let width = usize::from(area.width);
    let mut lines = Vec::new();
    let mut marks: Vec<(usize, u16, u16, Click)> = Vec::new();
    if let Some((purpose, text)) = &page.typing
        && *purpose != Purpose::Search
    {
        let label = match purpose {
            Purpose::Add => "remember",
            Purpose::Correct => "correct",
            Purpose::Topics => "topics",
            Purpose::Search => "search",
            Purpose::Entity => "find entity",
            Purpose::Time => "When was it true? yesterday, 3 days ago, 2026-12-24 · ↑↓",
        };
        lines.push(Line::styled(label, theme.accent));
        lines.extend(
            wrap(text, width)
                .into_iter()
                .map(|l| Line::styled(l, theme.strong)),
        );
        if *purpose == Purpose::Entity {
            for (index, found) in page.suggestions().iter().enumerate() {
                let mark = if index == page.pick { ">" } else { " " };
                let scope = if found.private { "private" } else { "shared" };
                lines.push(Line::styled(
                    format!("{mark} {} · {scope}", found.name),
                    if index == page.pick {
                        theme.strong
                    } else {
                        theme.muted
                    },
                ));
            }
            if page
                .names
                .as_ref()
                .is_some_and(|(_, view)| view.more && !page.suggestions().is_empty())
            {
                lines.push(Line::styled(
                    "  more names match · keep typing",
                    theme.muted,
                ));
            }
        }
        lines.push(Line::default());
    }
    let wanted = page.open.or(page.peek());
    let found = page
        .loaded
        .as_ref()
        .and_then(|l| l.detail.as_ref())
        .filter(|d| Some(d.memory.id) == wanted);
    if page.mode == Mode::Connections {
        lines.push(Line::styled(page.graph_time_label(), theme.muted));
        if let Some(error) = page.graph_error {
            lines.push(Line::styled(error, theme.muted));
        }
        if let Some(graph) = page.connections() {
            if !page.query.is_empty() {
                let said = format!("only what mentions \"{}\" · esc shows all", page.query);
                lines.push(Line::styled(said, theme.attention));
            }
            let arrow = if theme.unicode { "→" } else { "->" };
            if area.width >= 64
                && area.height >= 18
                && let Some(map) = memory_map::build(
                    theme,
                    &page.graph_query,
                    &graph.claims,
                    page.graph_index,
                    width,
                )
            {
                let first = lines.len();
                for (row, x, w, click) in map.spots {
                    marks.push((first + row, x, w, click));
                }
                lines.extend(map.lines);
                lines.push(Line::default());
            }
            for (index, claim) in graph.claims.iter().enumerate() {
                marks.push((lines.len(), 0, area.width, Click::Row(index)));
                let selection = if index == page.graph_index { ">" } else { " " };
                let text = format!(
                    "{selection} {} {arrow} {} {arrow} {}{}",
                    claim.subject_label,
                    claim.predicate.replace('_', " "),
                    claim.object_label,
                    if claim.conflicting {
                        " · competing claim"
                    } else {
                        ""
                    }
                );
                if index == page.graph_index {
                    let whole = wrap(&text, width).into_iter();
                    lines.extend(whole.map(|line| Line::styled(line, theme.accent)));
                } else {
                    let short = fit(&text, width, theme.glyphs.ellipsis);
                    lines.push(Line::styled(short, theme.strong));
                }
                if index == page.graph_index {
                    let valid = match (claim.valid_from, claim.valid_until) {
                        (Some(start), Some(end)) => {
                            format!("valid {} to {}", moment(start.0), moment(end.0))
                        }
                        (Some(start), None) => format!("valid from {}", moment(start.0)),
                        _ => "valid dates unknown".to_owned(),
                    };
                    lines.push(Line::styled(
                        format!(
                            "  {valid} · learned {} · {}",
                            since(claim.recorded_at),
                            if claim.private { "private" } else { "shared" }
                        ),
                        theme.muted,
                    ));
                    if let Some(evidence) = &claim.evidence {
                        let from = format!("  {}", evidence.locator);
                        let from = fit(&from, width, theme.glyphs.ellipsis);
                        lines.push(Line::styled(from, theme.muted));
                    }
                    let chips = [
                        ("follow ↵", KeyCode::Enter),
                        ("source g", KeyCode::Char('g')),
                        ("ask an agent q", KeyCode::Char('q')),
                        ("back b", KeyCode::Char('b')),
                    ];
                    let mut spans = vec![Span::raw("  ")];
                    let mut at = 2u16;
                    for (label, code) in chips {
                        let label = if theme.unicode {
                            label.to_owned()
                        } else {
                            label.replace('↵', "enter")
                        };
                        let w = label.chars().count() as u16;
                        marks.push((lines.len(), at, w, Click::Key(code)));
                        spans.push(Span::styled(label, theme.accent));
                        spans.push(Span::raw("   "));
                        at += w + 3;
                    }
                    lines.push(Line::from(spans));
                }
            }
            if graph.lagging {
                lines.push(Line::styled(
                    "Connections are updating. Search Memory for the source notes.",
                    theme.muted,
                ));
            } else if graph.claims.is_empty() && !graph.limited {
                lines.push(Line::styled("No matching connections", theme.muted));
            }
            if graph.limited {
                let status = if graph.claims.is_empty() {
                    "Graph query limit reached. Narrow the search or use Memory notes."
                } else {
                    if graph.next.is_some() {
                        "Older links exist · o shows them"
                    } else {
                        "Showing a bounded neighborhood"
                    }
                };
                lines.push(Line::styled(status, theme.muted));
            }
        }
        let keys =
            "/ search · ↑/↓ choose · enter follow · esc back · t time · h all periods · g source";
        for line in wrap(keys, width) {
            lines.push(Line::styled(line, theme.muted));
        }
    }
    if !page.graph_focused() {
        match found {
            Some(detail) if page.mode == Mode::Connections => {
                lines.extend(connections(app, theme, detail, width));
            }
            Some(detail) => lines.extend(note(page, theme, detail, width)),
            None if wanted.is_some() || page.loaded.is_none() => {
                lines.push(Line::styled("asking the daemon", theme.muted));
            }
            None => {}
        }
    }
    let most = lines.len().saturating_sub(usize::from(area.height));
    let scroll = if page.open.is_some() || page.connections().is_some() {
        usize::from(page.scroll).min(most)
    } else {
        0
    };
    let shown: Vec<Line<'static>> = lines.into_iter().skip(scroll).collect();
    frame.render_widget(Paragraph::new(shown), area);
    for (line, x, w, click) in marks {
        let Some(row) = line
            .checked_sub(scroll)
            .filter(|row| *row < usize::from(area.height))
        else {
            continue;
        };
        let spot = Rect::new(
            area.x + x,
            area.y + row as u16,
            w.min(area.width.saturating_sub(x)),
            1,
        );
        theme.target(spot, click);
    }
}

struct Sheet<'a> {
    theme: &'a Theme,
    width: usize,
    lines: Vec<Line<'static>>,
}

impl Sheet<'_> {
    fn say(&mut self, text: &str, style: Style) {
        let wrapped = wrap(text, self.width);
        self.lines
            .extend(wrapped.into_iter().map(|l| Line::styled(l, style)));
    }

    fn led(&mut self, lead: &str, tone: Style, text: &str, style: Style) {
        let indent = Span::raw(lead).width();
        let parts = wrap(text, self.width.saturating_sub(indent));
        for (n, part) in parts.into_iter().enumerate() {
            let lead = if n == 0 {
                lead.to_owned()
            } else {
                " ".repeat(indent)
            };
            self.lines.push(Line::from(vec![
                Span::styled(lead, tone),
                Span::styled(part, style),
            ]));
        }
    }

    fn gap(&mut self) {
        self.lines.push(Line::default());
    }

    fn section(&mut self, name: &str) {
        self.gap();
        self.lines.push(kit::section(self.theme, name));
    }

    fn given_to(&mut self, detail: &MemoryDetail, app: Option<&App>) {
        let theme = self.theme;
        let g = theme.glyphs;
        if detail.used_by.is_empty() {
            self.say("no task yet", theme.muted);
        }
        let last = detail.used_by.len().saturating_sub(1);
        for (index, used) in detail.used_by.iter().enumerate() {
            let status = app
                .and_then(|app| app.runs.iter().find(|r| r.id == used.run))
                .map(|r| r.status);
            let mark = match status {
                Some(RunState::Completed) => g.done,
                Some(RunState::Failed | RunState::Cancelled) => g.failed,
                _ => g.bullet,
            };
            let branch = match (app.is_some(), theme.unicode, index == last) {
                (false, ..) => String::new(),
                (true, false, _) => "`-> ".to_owned(),
                (true, true, true) => "└──▶ ".to_owned(),
                (true, true, false) => "├──▶ ".to_owned(),
            };
            let again = if used.refreshed > 0 {
                format!("  {} refreshed when this changed", g.sep)
            } else {
                String::new()
            };
            self.led(
                &format!("{branch}{mark} "),
                theme.muted,
                &format!("@{}  {}{again}", used.agent, used.input),
                Style::new(),
            );
        }
    }
}

fn connections(
    app: &App,
    theme: &Theme,
    detail: &MemoryDetail,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let (bar, stem, arrow) = if theme.unicode {
        ("┃ ", "      │", "      ▼")
    } else {
        ("| ", "      |", "      v")
    };
    let mut sheet = Sheet {
        theme,
        width,
        lines: Vec::new(),
    };
    sheet.lines.push(kit::section(theme, "CAME FROM"));
    if detail.evidence.is_empty() {
        sheet.say("no recorded source", theme.muted);
    }
    for source in &detail.evidence {
        let said = if source.source.is_empty() {
            "a task since removed"
        } else {
            &source.source
        };
        let text = format!("{said} {} {}", g.sep, since(source.observed_at));
        sheet.led(bar, theme.muted, &text, Style::new());
    }
    sheet.say(stem, theme.border);
    sheet.say(arrow, theme.border);
    let (glyph, style) = kit::kind(theme, detail.memory.kind);
    sheet.led(
        &format!("{glyph} "),
        style,
        title(&readable(&detail.memory.content)),
        theme.accent,
    );
    sheet.led(
        "  ",
        theme.muted,
        &readable(&detail.memory.content),
        theme.muted,
    );
    sheet.say(stem, theme.border);
    sheet.lines.push(kit::section(theme, "GIVEN TO"));
    sheet.given_to(detail, Some(app));
    sheet.gap();
    sheet.say(
        &format!(
            "g opens the latest of those tasks {} being given a note does not prove it was used",
            g.sep
        ),
        theme.muted,
    );
    sheet.lines
}

fn note(
    page: &MemoryPage,
    theme: &Theme,
    detail: &MemoryDetail,
    width: usize,
) -> Vec<Line<'static>> {
    let g = theme.glyphs;
    let note: &MemoryView = &detail.memory;
    let mut sheet = Sheet {
        theme,
        width,
        lines: Vec::new(),
    };
    let sees = match (&note.owner, note.urgency) {
        (Some(owner), _) => format!("private to @{owner}"),
        (None, Urgency::Rule) => "shared: every agent follows it".to_owned(),
        (None, _) => "shared with agents allowed to read shared notes".to_owned(),
    };
    let (glyph, style) = kit::kind(theme, note.kind);
    let mut about = format!(" {} {sees} {} {}", g.sep, g.sep, note.status.as_str());
    if note.urgency != Urgency::Knowledge {
        about.push_str(&format!(" {} {}", g.sep, note.urgency.as_str()));
    }
    sheet.led(
        &format!("{glyph} {}", named(note.kind)),
        style,
        &about,
        theme.muted,
    );
    sheet.gap();
    let content = readable(&note.content);
    let heading = title(&content);
    if heading.len() < content.trim().trim_end_matches('.').len() {
        sheet.say(heading, theme.strong);
        sheet.gap();
        sheet.say(&content, Style::new());
    } else {
        sheet.say(&content, theme.strong);
    }
    if !note.topics.is_empty() {
        sheet.gap();
        let topics: Vec<String> = note.topics.iter().map(|t| format!("#{t}")).collect();
        sheet.say(&topics.join("  "), style);
    }
    if note.stale {
        sheet.gap();
        sheet.say(
            "Not used now: the file it came from no longer says this. It returns if the file does.",
            theme.attention,
        );
    }
    if note.status == MemoryStatus::Proposed {
        let what = match note.replaces {
            Some(_) => "A proposed change. Accepting it updates the note it is about.",
            None => "Suggested: your own words do not show this, so it is not used yet.",
        };
        sheet.gap();
        sheet.say(what, theme.attention);
        let keys = match page.held.filter(|(_, held, _)| *held == note.id) {
            Some((_, _, true)) => "accepted    u undo    any other key saves it",
            Some((_, _, false)) => "rejected    u undo    any other key saves it",
            None => "y accept    n reject",
        };
        sheet.say(keys, theme.attention);
    }
    if page.sharing {
        sheet.gap();
        sheet.say(
            "Share this with the project? Agents allowed to read shared notes will be given it. \
             Enter shares.",
            theme.attention,
        );
    }
    if page.confirming {
        sheet.gap();
        sheet.say(
            "Forget this? Its text and what was derived from it are erased, and tasks that saw \
             it are no longer replayed to models. Your task history and backups keep what they \
             already hold. Enter forgets.",
            theme.error,
        );
    }
    let sharing = if note.owner.is_some() {
        "share"
    } else {
        "make private"
    };
    sheet.gap();
    let actions = format!("e correct   f forget   p {sharing}   u urgency   t topics");
    if Span::raw(actions.as_str()).width() <= width {
        sheet.say(&actions, theme.muted);
    } else {
        for part in wrap(
            &actions.replace("   ", &format!(" {} ", theme.glyphs.sep)),
            width,
        ) {
            sheet.say(&part, theme.muted);
        }
    }
    sheet.section("WHERE IT CAME FROM");
    let bar = if theme.unicode { "┃ " } else { "| " };
    if detail.evidence.is_empty() {
        sheet.say("no recorded source", theme.muted);
    }
    for source in &detail.evidence {
        match &source.quote {
            Some(quote) => sheet.led(bar, style, &format!("\"{quote}\""), Style::new()),
            None if source.source.is_empty() => {
                sheet.led(bar, style, "a task since removed", Style::new());
            }
            None => sheet.led(bar, style, &source.source, Style::new()),
        }
        sheet.led(bar, style, &since(source.observed_at), theme.muted);
    }
    if !detail.revisions.is_empty() {
        sheet.section("HISTORY");
        let mut revisions: Vec<_> = detail.revisions.iter().collect();
        revisions.sort_by_key(|r| std::cmp::Reverse(r.revision));
        let (filled, hollow, line) = if theme.unicode {
            ("●", "○", "│")
        } else {
            ("*", "o", "|")
        };
        for (index, revision) in revisions.iter().enumerate() {
            let older = revisions.get(index + 1);
            let dot = if index == 0 { filled } else { hollow };
            let mut head = format!("v{}  by {}", revision.revision, who(revision.author));
            if revision.urgency != Urgency::Knowledge {
                head.push_str(&format!(" {} {}", g.sep, revision.urgency.as_str()));
            }
            head.push_str(&format!(" {} {}", g.sep, since(revision.recorded_at)));
            sheet.led(&format!("{dot} "), style, &head, theme.muted);
            let rail = if older.is_some() {
                format!("{line}   ")
            } else {
                "    ".to_owned()
            };
            match older {
                Some(old) if old.content != revision.content => {
                    let before = readable(&old.content);
                    sheet.led(&format!("{rail}- "), theme.error, &before, theme.error);
                    sheet.led(
                        &format!("{rail}+ "),
                        theme.accent,
                        &readable(&revision.content),
                        theme.accent,
                    );
                }
                _ => sheet.led(
                    &rail,
                    theme.border,
                    &readable(&revision.content),
                    Style::new(),
                ),
            }
        }
    }
    sheet.section("GIVEN TO (g opens the latest)");
    sheet.given_to(detail, None);
    sheet.say("being given a note does not prove it was used", theme.muted);
    sheet.lines
}

fn moment(ms: i64) -> String {
    when::show(ms, &when::zone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_title_is_the_first_clause_and_is_cut_between_words() {
        assert_eq!(
            title("Resolve Cargo.toml from the root, and mind case."),
            "Resolve Cargo.toml from the root"
        );
        assert_eq!(title("Deploys: Tuesdays only."), "Deploys: Tuesdays only");
        assert_eq!(
            title("Asked: write the guide\nAnswered: done"),
            "write the guide"
        );
        assert_eq!(title("The database is SQLite."), "The database is SQLite");
        assert_eq!(title(""), "");
        assert_eq!(
            headline("one two three four five six seven", 18, "…"),
            "one two three…"
        );
        assert_eq!(headline("日本語日本語日本語日本語", 7, "…"), "日本語…");
    }
}
