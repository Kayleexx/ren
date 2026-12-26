use super::*;

impl App {
    pub(super) fn runs_key(&mut self, code: KeyCode) -> Vec<Effect> {
        let found = crate::tui::runs::listed(self, "");
        let last = found.len().saturating_sub(1);
        let at = self.run_index.min(last);
        let needed = match found.get(at) {
            Some(crate::tui::runs::Listed::Need { needed, .. }) => Some(*needed),
            _ => None,
        };
        let chosen = found
            .get(at)
            .and_then(|item| item.run(self))
            .map(|id| (id, self.runs.iter().find(|run| run.id == id)));
        self.run_index = at;
        match code {
            KeyCode::Up => self.run_index = at.saturating_sub(1),
            KeyCode::Down => self.run_index = (at + 1).min(last),
            KeyCode::Enter => {
                if let Some(needed) = needed {
                    return self.attend(needed);
                }
                if let Some((run, _)) = chosen {
                    return self.open(run, false);
                }
            }
            KeyCode::Char('l') => {
                if let Some(needed) = needed {
                    self.attention.postpone(needed);
                }
            }
            KeyCode::Char('c') => {
                if let Some((run, _)) = chosen {
                    self.lens_wanted = true;
                    return self.open(run, false);
                }
            }
            KeyCode::Char('s') => {
                if let Some((run, Some(shown))) = chosen
                    && unfinished(shown.status)
                {
                    return self.open(run, true);
                }
            }
            KeyCode::Char('/') => {
                self.overlay = Some(Overlay::History {
                    query: String::new(),
                    index: 0,
                });
            }
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help(0)),
            _ => {}
        }
        vec![]
    }

    fn field(&mut self) -> Option<&mut String> {
        match &mut self.overlay {
            Some(Overlay::NewAgent(form)) => form.text(),
            Some(Overlay::YourName(name)) => Some(name),
            Some(Overlay::Chats(chats)) => chats.renaming.as_mut(),
            Some(_) => None,
            None if self.view == View::Memory => self.memory.typing.as_mut().map(|(_, text)| text),
            None => None,
        }
    }

    pub(super) fn starter_key(&mut self, code: KeyCode) -> Option<Vec<Effect>> {
        let fresh = self.conversation.is_empty() && self.runs.is_empty();
        if !fresh || !self.composer.is_empty() {
            self.starter = None;
            return None;
        }
        let last = welcome::STARTERS.len() - 1;
        match (code, self.starter) {
            (KeyCode::Down, at) => {
                self.starter = Some(at.map_or(0, |at| (at + 1).min(last)));
            }
            (KeyCode::Up, Some(at)) => self.starter = at.checked_sub(1),
            (KeyCode::Enter, Some(at)) => {
                self.starter = None;
                if at == last {
                    return Some(self.new_agent(NewAgent::new()));
                }
                if let Some((text, _)) = welcome::STARTERS.get(at) {
                    self.composer.insert(text);
                }
            }
            _ => {
                self.starter = None;
                return None;
            }
        }
        Some(vec![])
    }

    pub(in crate::tui) fn key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        let key = match self.lettered(self.translated(key)) {
            Ok(key) => key,
            Err(done) => return done,
        };
        // Moving on means a task asked for earlier must not pop up.
        self.awaiting = None;
        self.notice = None;
        match key.code {
            KeyCode::Char('z') if control => {
                return self
                    .end_bypass()
                    .into_iter()
                    .chain([Effect::Suspend])
                    .collect();
            }
            KeyCode::Char('r') if control && self.offline => return vec![Effect::Reconnect],
            KeyCode::Char('g') if control => {
                self.pet.greet();
                self.greeted = self.pet.clock();
                return vec![];
            }
            _ => {}
        }
        if control
            && let KeyCode::Char(erase @ ('u' | 'w')) = key.code
            && let Some(text) = self.field()
        {
            let kept = text.trim_end();
            let word = kept.rfind(char::is_whitespace).map_or(0, |at| at + 1);
            text.truncate(if erase == 'w' { word } else { 0 });
            return vec![];
        }
        if self.overlay.is_some() && control && key.code == KeyCode::Char('d') {
            self.quit = true;
            return vec![];
        }
        // Actions are reachable from every page that holds nothing typed.
        let page = !matches!(
            self.overlay,
            None | Some(Overlay::Setup(_) | Overlay::NewAgent(_))
        );
        if page && control && key.code == KeyCode::Char('k') {
            self.under = None;
            self.overlay = Some(Overlay::Palette(Box::default()));
            return vec![];
        }
        if matches!(key.code, KeyCode::Tab | KeyCode::BackTab)
            && matches!(
                self.overlay,
                Some(
                    Overlay::Task(_)
                        | Overlay::Settings { .. }
                        | Overlay::Permissions(_)
                        | Overlay::Status(..)
                )
            )
        {
            self.overlay = None;
            self.back = None;
        }
        if control && matches!(self.overlay, Some(Overlay::Task(_))) {
            match key.code {
                KeyCode::Char('r') => return self.act("raw", ""),
                KeyCode::Char('y') => {
                    if let Some(Overlay::Task(page)) = self.overlay.take() {
                        self.under = Some(Box::new(page));
                        self.overlay = Some(Overlay::Copy { index: 0 });
                    }
                    return vec![];
                }
                _ => {}
            }
        }
        // A held ctrl or alt is a shortcut, never a typed letter or an answer.
        let shortcut = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
            && matches!(key.code, KeyCode::Char(c) if c != 'c');
        if shortcut
            && self
                .overlay
                .as_ref()
                .is_some_and(|o| !matches!(o, Overlay::Chats(_)))
        {
            return vec![];
        }
        if let Some(overlay) = self.overlay.take() {
            let page = matches!(overlay, Overlay::Task(_));
            let effects = self.overlay_key(overlay, key);
            if page && self.overlay.is_none() && effects.is_empty() {
                self.overlay = self.back.take().map(Overlay::Palette);
                self.searching.clear();
            }
            return effects;
        }
        if self.view == View::Memory {
            let typing = self.memory.typing.is_some() || self.memory.confirming;
            if control && key.code == KeyCode::Char('c') && typing {
                self.memory.cancel_input();
                return vec![];
            }
            if !control && let Some(effects) = self.memory_key(key.code) {
                return effects;
            }
        }
        if self.view == View::Work && self.overlay.is_none() {
            if control && key.code == KeyCode::Char('o') {
                self.steps.toggle_mode();
                return vec![];
            }
            if self.steps.handle(key.code) {
                return vec![];
            }
        }
        if self.view == View::Work
            && let Some(effects) = self
                .suggest_key(key)
                .or_else(|| self.lounge_key(key))
                .or_else(|| self.journal_key(key))
                .or_else(|| self.inline_key(key))
        {
            return effects;
        }
        match key.code {
            KeyCode::Char('r') if control => return self.act("raw", ""),
            KeyCode::Char('y') if control => {
                return match self.composer.selected() {
                    Some(text) => vec![Effect::Copy(text.to_owned())],
                    None => self.act("copy", ""),
                };
            }
            KeyCode::Char('t') if control => return self.act("sidebar", ""),
            KeyCode::Char('l') if control => return self.latest_task(),
            KeyCode::Char('c') if control && self.view == View::Runs => {
                return self.runs_key(KeyCode::Char('s'));
            }
            KeyCode::Char('c') if control && self.view != View::Work => {
                self.notice = Some("ctrl+c stops a task from its own chat, on home".to_owned());
                return vec![];
            }
            KeyCode::Char('c') if control => return self.interrupt(),
            KeyCode::Char('d') if control && self.composer.is_empty() => self.quit = true,
            KeyCode::Char('k') if control => {
                self.overlay = Some(Overlay::Palette(Box::default()));
            }
            KeyCode::Char('a') if control && self.attention.needs() > 0 => {
                return self.next_need();
            }
            KeyCode::Tab => self.cycle(1),
            KeyCode::BackTab => self.cycle(2),
            KeyCode::Esc if self.view == View::Work && self.composer.helper.is_some() => {
                self.composer.helper = None;
            }
            KeyCode::Esc => {
                self.notice = None;
                self.view = View::Work;
            }
            KeyCode::F(2) => {
                self.prefs.mouse = !self.prefs.mouse;
                self.notice = Some(
                    if self.prefs.mouse {
                        "mouse on: clicks work, hold shift to select text"
                    } else {
                        "mouse off: drag selects text, f2 turns it on"
                    }
                    .to_owned(),
                );
            }
            KeyCode::PageUp => self.reading.scroll(8),
            KeyCode::PageDown => self.reading.scroll(-8),
            code => {
                return match self.view {
                    View::Work => self.compose(code, key.modifiers),
                    View::Team => self.team(code),
                    View::Runs => self.runs_key(code),
                    View::Memory => {
                        if code == KeyCode::Char('?') {
                            self.overlay = Some(Overlay::Help(0));
                        }
                        vec![]
                    }
                };
            }
        }
        vec![]
    }

    /// `None` leaves the key to the shell.
    pub(super) fn memory_key(&mut self, code: KeyCode) -> Option<Vec<Effect>> {
        self.memory.graph_reader = Some(self.selected.clone());
        let workspace = self.workspace.as_ref().map(|w| w.id)?;
        match self.memory.key(code, workspace, &self.selected) {
            memory::Key::Ignored => None,
            memory::Key::Done => Some(vec![]),
            memory::Key::Open(run) => Some(self.open(run, false)),
            memory::Key::Names(agent, text) => Some(vec![Effect::Names(agent, text)]),
            memory::Key::Compose(text) => {
                self.composer.set(text);
                self.view = View::Work;
                self.home = false;
                self.entry = None;
                self.notice = Some(format!(
                    "nothing was sent {} edit it and press enter to ask @{}",
                    "·", self.selected
                ));
                Some(vec![])
            }
            memory::Key::Spend(ask) => {
                let view = self.memory.loaded.as_ref().map(|l| l.learning.clone())?;
                Some(self.ask_to_spend(ask, &view))
            }
            memory::Key::Ask(ask) => {
                self.notice = None;
                Some(vec![Effect::Memory(ask)])
            }
        }
    }

    /// With vim keys on, `j` and `k` move in lists that take no typing.
    pub(super) fn translated(&self, mut key: KeyEvent) -> KeyEvent {
        let listing = match &self.overlay {
            None => {
                matches!(self.view, View::Team | View::Runs)
                    || self.view == View::Memory && self.memory.typing.is_none()
            }
            Some(Overlay::Settings { .. } | Overlay::Task(_) | Overlay::Permissions(_)) => true,
            Some(Overlay::Setup(setup)) => setup.listing(),
            Some(_) => false,
        };
        if self.prefs.vim && listing && key.modifiers.is_empty() {
            match key.code {
                KeyCode::Char('j') => key.code = KeyCode::Down,
                KeyCode::Char('k') => key.code = KeyCode::Up,
                _ => {}
            }
        }
        key
    }

    pub(in crate::tui) fn show(&mut self, view: View) {
        if view != self.view && !self.pet.still {
            self.slid = Some((self.view, self.pet.now));
        }
        self.view = view;
    }

    pub(super) fn cycle(&mut self, steps: usize) {
        let views: Vec<View> = crate::tui::view::tabs(self, self.view)
            .into_iter()
            .map(|(view, _)| view)
            .collect();
        if views.len() == 1 {
            self.notice = Some(
                "memory and activity appear here once you need them; /settings shows them now"
                    .to_owned(),
            );
            return;
        }
        let current = views.iter().position(|v| *v == self.view).unwrap_or(0);
        let steps = if steps == 1 { 1 } else { views.len() - 1 };
        self.show(views[(current + steps) % views.len()]);
        self.notice = None;
    }

    /// Ctrl+C cancels the visible task, or clears the composer. It never stops other work.
    pub(super) fn interrupt(&mut self) -> Vec<Effect> {
        let active = self.active_run().map(|r| r.id);
        if let Some(run) = active.filter(|run| !self.held(*run)) {
            self.notice = Some(CANCELLING.to_owned());
            return vec![Effect::Send(Request::Cancel { run })];
        }
        if self.composer.is_empty() {
            self.notice = Some(match active {
                Some(_) => "nothing is running; /cancel ends the stopped goal".to_owned(),
                None => "nothing is running; ctrl+d leaves".to_owned(),
            });
        }
        self.composer.clear();
        vec![]
    }

    pub(in crate::tui) fn picker(&mut self, filter: &str) {
        self.overlay = Some(Overlay::Palette(Box::new(Finder {
            input: filter.to_owned(),
            group: crate::tui::finder::AGENTS,
            ..Finder::default()
        })));
    }

    pub(super) fn compose(&mut self, code: KeyCode, modifiers: KeyModifiers) -> Vec<Effect> {
        let control = modifiers.contains(KeyModifiers::CONTROL);
        let alt = modifiers.contains(KeyModifiers::ALT);
        let selecting = modifiers.contains(KeyModifiers::SHIFT);
        let word = control || alt;
        let tall = self.composer.contains('\n');
        if !control
            && !alt
            && let Some(effects) = self.starter_key(code)
        {
            return effects;
        }
        let length = self.composer.len();
        match code {
            KeyCode::Char('/') if self.composer.is_empty() && !control && !alt => {
                self.composer.insert("/");
                self.composer.command = true;
            }
            KeyCode::Backspace if self.composer.is_empty() => self.composer.helper = None,
            KeyCode::Char('?') if self.composer.is_empty() => self.overlay = Some(Overlay::Help(0)),
            KeyCode::Char('j') if control => self.composer.insert("\n"),
            KeyCode::Char('w') if control => self.composer.erase(Move::WordLeft),
            KeyCode::Char('u') if control => self.composer.erase(Move::LineStart),
            KeyCode::Char('a') if control => self.composer.go(Move::LineStart, false),
            KeyCode::Char('e') if control => return self.act("editor", ""),
            KeyCode::Char('p') if control => self.composer.recall(true),
            KeyCode::Char('n') if control => self.composer.recall(false),
            KeyCode::Char('b') if alt => self.composer.go(Move::WordLeft, false),
            KeyCode::Char('f') if alt => self.composer.go(Move::WordRight, false),
            KeyCode::Char('@') if self.suggest.asking && self.composer == "@" => {}
            KeyCode::Char(c) if !control && !alt => {
                self.composer.insert(c.encode_utf8(&mut [0; 4]));
            }
            KeyCode::Backspace if word => self.composer.erase(Move::WordLeft),
            KeyCode::Backspace => self.composer.erase(Move::Left),
            KeyCode::Delete => self.composer.erase(Move::Right),
            KeyCode::Left if word => self.composer.go(Move::WordLeft, selecting),
            KeyCode::Right if word => self.composer.go(Move::WordRight, selecting),
            KeyCode::Left => self.composer.go(Move::Left, selecting),
            KeyCode::Right => self.composer.go(Move::Right, selecting),
            KeyCode::Home => self.composer.go(Move::LineStart, selecting),
            KeyCode::End => self.composer.go(Move::LineEnd, selecting),
            KeyCode::Enter if alt || selecting => self.composer.insert("\n"),
            KeyCode::Enter => return self.submit(),
            KeyCode::Up if tall => self.composer.go(Move::Up, selecting),
            KeyCode::Down if tall => self.composer.go(Move::Down, selecting),
            KeyCode::Up => self.reading.scroll(1),
            KeyCode::Down => self.reading.scroll(-1),
            _ => {}
        }
        if self.composer.len() != length {
            self.typed();
        }
        vec![]
    }

    pub(super) fn team(&mut self, code: KeyCode) -> Vec<Effect> {
        let chosen = self.agents.get(self.team_index).map(|a| a.name.clone());
        let current = chosen
            .as_ref()
            .and_then(|a| self.current_run(a))
            .map(|r| r.id);
        // The row after the last agent is "+ new".
        match code {
            KeyCode::Up | KeyCode::Left => {
                self.team_index = self.team_index.saturating_sub(1);
            }
            KeyCode::Down | KeyCode::Right => {
                self.team_index = (self.team_index + 1).min(self.agents.len());
            }
            // A working agent shows its task; a free one takes a new one.
            KeyCode::Enter => match (chosen, current) {
                (_, Some(run)) => return self.open(run, false),
                (Some(agent), None) => return self.select(agent),
                (None, None) => return self.new_agent(NewAgent::new()),
            },
            KeyCode::Char('s') => {
                if let Some(run) = current {
                    return self.open(run, true);
                }
            }
            KeyCode::Char('t') => {
                if let Some(agent) = chosen {
                    self.overlay = Some(Overlay::History {
                        query: format!("@{agent} "),
                        index: 0,
                    });
                }
            }
            KeyCode::Char('d') => self.model_details = !self.model_details,
            KeyCode::Char('m') => {
                if let Some(agent) = chosen {
                    self.memory.of(agent);
                    return self.act("memory", "");
                }
            }
            KeyCode::Char('c') => return self.act("model", ""),
            KeyCode::Char('p') => {
                if let Some(agent) = chosen {
                    return self.permissions(agent);
                }
            }
            KeyCode::Char('+') => return self.new_agent(NewAgent::new()),
            KeyCode::Char('e') => {
                if let Some(agent) = self.agents.get(self.team_index) {
                    self.overlay = Some(Overlay::NewAgent(NewAgent::edit(agent)));
                }
            }
            KeyCode::Char('?') => self.overlay = Some(Overlay::Help(0)),
            _ => {}
        }
        vec![]
    }

    pub(in crate::tui) fn picker_matches(&self, filter: &str) -> Vec<&AgentView> {
        let filter = filter.to_ascii_lowercase();
        self.agents
            .iter()
            .filter(|agent| {
                // Subsequence match: "sr" finds "sora".
                let mut letters = agent.name.as_str().chars().map(|c| c.to_ascii_lowercase());
                filter.chars().all(|wanted| letters.any(|c| c == wanted))
            })
            .collect()
    }
}
