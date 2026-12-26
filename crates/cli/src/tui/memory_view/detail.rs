use super::*;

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

pub(super) fn connections(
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

pub(super) fn note(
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
