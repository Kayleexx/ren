use super::*;

pub(in crate::tui) type Shortcut = (KeyCode, String);

fn listed(found: &[(char, &str)]) -> Vec<Shortcut> {
    let named = |(key, does): &(char, &str)| (KeyCode::Char(*key), (*does).to_owned());
    found.iter().map(named).collect()
}

pub(in crate::tui) fn named(code: KeyCode) -> String {
    match code {
        KeyCode::Char(c) if c.is_uppercase() => format!("alt+shift+{}", c.to_lowercase()),
        KeyCode::Char(c) => format!("alt+{c}"),
        other => format!("alt+{}", other.to_string().to_lowercase()),
    }
}

impl App {
    pub(in crate::tui) fn page(&self) -> Option<&Overlay> {
        match &self.overlay {
            Some(Overlay::Palette(finder)) => finder.beneath.as_deref(),
            Some(Overlay::Copy { .. }) => None,
            other => other.as_ref(),
        }
    }

    pub(in crate::tui) fn shortcuts(&self) -> Vec<Shortcut> {
        match self.page() {
            None if self.view == View::Work => self.home_shortcuts(),
            _ if !self.acts() => Vec::new(),
            None => match self.view {
                View::Work => Vec::new(),
                View::Team => self.team_shortcuts(),
                View::Runs => self.runs_shortcuts(),
                View::Memory if self.workspace.is_none() => Vec::new(),
                View::Memory => listed(&self.memory.shortcuts()),
            },
            Some(Overlay::Task(page)) => tasks::shortcuts(page),
            Some(Overlay::Status(..)) => {
                let live = if self.prefs.usage { "hide" } else { "show" };
                vec![(KeyCode::Char('u'), format!("{live} the live usage gauge"))]
            }
            Some(Overlay::Permissions(page)) => {
                listed(&page.shortcuts(self.bypass_on(&page.agent)))
            }
            Some(Overlay::Plan(plan)) => listed(&plan.shortcuts()),
            Some(Overlay::Setup(setup)) => listed(&setup.shortcuts()),
            Some(Overlay::Question(operation, _)) => self.question_shortcuts(*operation),
            Some(_) => Vec::new(),
        }
    }

    fn home_shortcuts(&self) -> Vec<Shortcut> {
        let mut found = Vec::new();
        if self.steps.focus.is_some() {
            found.push((KeyCode::Char('a'), "open or close all steps".to_owned()));
        } else {
            found.push((KeyCode::Enter, "start a new line".to_owned()));
        }
        if !self.composer.is_empty() {
            found.extend(listed(&[('b', "back one word"), ('f', "forward one word")]));
            found.push((KeyCode::Backspace, "erase the last word".to_owned()));
        }
        found
    }

    fn team_shortcuts(&self) -> Vec<Shortcut> {
        let mut found = Vec::new();
        if let Some(agent) = self.agents.get(self.team_index) {
            if self.current_run(&agent.name).is_some() {
                found.push(('s', "stop its task"));
            }
            found.extend([
                ('t', "its tasks"),
                ('m', "its memory"),
                ('p', "what it may do"),
                ('e', "edit this agent"),
            ]);
        }
        found.extend([('c', "choose the model"), ('d', "more about the model")]);
        listed(&found)
    }

    fn runs_shortcuts(&self) -> Vec<Shortcut> {
        let rows = crate::tui::runs::listed(self, "");
        let Some(row) = rows.get(self.run_index.min(rows.len().saturating_sub(1))) else {
            return Vec::new();
        };
        let mut found = Vec::new();
        if matches!(row, crate::tui::runs::Listed::Need { .. }) {
            found.push(('l', "leave this for later"));
        }
        if let Some(run) = row.run(self) {
            found.push(('c', "what the model was given"));
            let shown = self.runs.iter().find(|shown| shown.id == run);
            if shown.is_some_and(|shown| unfinished(shown.status)) {
                found.push(('s', "stop this task"));
            }
        }
        listed(&found)
    }

    fn question_shortcuts(&self, operation: OperationId) -> Vec<Shortcut> {
        let Some(approval) = self.attention.approval(operation).filter(|_| !self.offline) else {
            return Vec::new();
        };
        let shown = self.answerable(approval);
        let names = crate::tui::inline::answers(approval);
        let keys: &[char] = match approval.kind {
            protocol::ApprovalKind::Permission => &['o', 'a', 'd'],
            protocol::ApprovalKind::Outcome => &['y', 'n'],
        };
        keys.iter()
            .map(|key| KeyCode::Char(*key))
            .zip(names)
            .filter(|(code, _)| attention::answer(approval, *code, shown).is_some())
            .collect()
    }

    pub(super) fn open_menu(&mut self) -> bool {
        let beneath = match self.overlay.take() {
            Some(Overlay::Palette(finder)) => finder.beneath,
            other => other.map(Box::new),
        };
        self.overlay = beneath.map(|page| *page);
        let keys = self.shortcuts();
        let blocked = match &self.overlay {
            Some(Overlay::NewAgent(_)) => true,
            Some(Overlay::Setup(_)) => keys.is_empty(),
            _ => false,
        };
        if !blocked {
            let beneath = self.overlay.take().map(Box::new);
            self.overlay = Some(Overlay::Palette(Box::new(Finder {
                keys,
                beneath,
                ..Finder::default()
            })));
        }
        !blocked
    }

    pub(super) fn press_shortcut(&mut self, chosen: &Shortcut) -> Vec<Effect> {
        if !self.shortcuts().contains(chosen) {
            self.notice = Some("that is no longer possible here".to_owned());
            return vec![];
        }
        self.key(KeyEvent::new(chosen.0, KeyModifiers::ALT))
    }

    pub(super) fn lift_menu(&mut self, message: &Msg) -> Option<Box<Finder>> {
        let for_menu = matches!(
            message,
            Msg::Key(_) | Msg::Paste(_) | Msg::Click(_) | Msg::Found(..)
        );
        match self.overlay.take() {
            Some(Overlay::Palette(mut finder)) if !for_menu && finder.beneath.is_some() => {
                self.overlay = finder.beneath.take().map(|page| *page);
                Some(finder)
            }
            other => {
                self.overlay = other;
                None
            }
        }
    }

    pub(super) fn lower_menu(&mut self, finder: Option<Box<Finder>>) {
        if let Some(mut finder) = finder {
            finder.beneath = self.overlay.take().map(Box::new);
            self.overlay = Some(Overlay::Palette(finder));
        }
    }
}
