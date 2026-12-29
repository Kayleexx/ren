use super::*;
use crate::tui::changes;

const TEST_COMMAND: usize = 500;

impl App {
    pub(in crate::tui) fn keep_under(&mut self, page: TaskPage) {
        self.under = Some(Box::new(page));
    }

    pub(in crate::tui) fn uncover(&mut self) {
        self.overlay = self.under.take().map(|page| Overlay::Task(*page));
    }

    fn scrolled(&self, skip: usize, code: KeyCode) -> Option<usize> {
        let skip = match code {
            KeyCode::Up => skip.saturating_sub(1),
            KeyCode::PageUp => skip.saturating_sub(8),
            KeyCode::Down => skip + 1,
            KeyCode::PageDown => skip + 8,
            _ => return None,
        };
        Some(skip.min(self.furthest.get()))
    }

    pub(super) fn new_agent(&mut self, form: NewAgent) -> Vec<Effect> {
        if self.exploring {
            return self.need_model("Choose a model before creating agents.");
        }
        self.overlay = Some(Overlay::NewAgent(form));
        vec![]
    }

    pub(super) fn permissions(&mut self, agent: AgentName) -> Vec<Effect> {
        self.overlay = Some(Overlay::Permissions(Permissions::new(agent.clone())));
        vec![Effect::Permissions {
            agent,
            change: None,
        }]
    }

    fn save_test_command(&mut self, command: &str) -> Vec<Effect> {
        self.overlay = Some(Overlay::Settings { index: 2 });
        let Some(workspace) = &mut self.workspace else {
            return vec![];
        };
        let command = command.trim();
        match protocol::named_test(command) {
            Some((name, run)) if workspace.test.is_some() => {
                let mine = format!("{name}: ");
                workspace.also.retain(|line| !line.starts_with(&mine));
                if !run.is_empty() {
                    workspace.also.push(command.to_owned());
                }
            }
            Some(_) => {}
            None => {
                workspace.test = (!command.is_empty()).then(|| command.to_owned());
                if workspace.test.is_none() {
                    workspace.also.clear();
                }
            }
        }
        vec![Effect::Send(Request::SetTestCommand {
            workspace: workspace.id,
            command: (!command.is_empty()).then(|| command.to_owned()),
        })]
    }

    fn save_search(&mut self, service: &str) -> Vec<Effect> {
        self.overlay = Some(Overlay::Settings { index: 3 });
        let Some(workspace) = &mut self.workspace else {
            return vec![];
        };
        let service = service.trim();
        let service = (!service.is_empty()).then(|| service.to_owned());
        workspace.search.clone_from(&service);
        vec![Effect::Send(Request::SetWebSearch { service })]
    }

    /// Handles a key while an overlay is open; the overlay is restored unless it closes.
    pub(super) fn overlay_key(&mut self, overlay: Overlay, key: KeyEvent) -> Vec<Effect> {
        let cancel = key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL));
        match overlay {
            Overlay::Setup(mut setup) => {
                let downloading = setup.downloading();
                if cancel && !setup.back() {
                    // Without a workspace there is nothing to go back to.
                    self.quit = self.setup_only || (self.workspace.is_none() && !self.exploring);
                    return vec![];
                }
                let effects = match (cancel, downloading) {
                    (true, true) => vec![Effect::CancelPull],
                    (true, false) => vec![],
                    (false, _) => setup.key(key.code),
                };
                self.overlay = Some(Overlay::Setup(setup));
                if matches!(effects.as_slice(), [Effect::Later]) {
                    // On behalf of a command there is no workspace to look around in.
                    self.quit = self.setup_only;
                    self.exploring = self.workspace.is_none();
                    self.overlay = None;
                    if self.exploring && !self.prefs.explore {
                        self.prefs.explore = true;
                        return vec![Effect::SavePrefs];
                    }
                    return vec![];
                }
                effects
            }
            Overlay::Copy { index } => {
                let found = self.copyable();
                let last = found.len().saturating_sub(1);
                let index = match key.code {
                    _ if cancel || key.code == KeyCode::Esc => {
                        self.overlay = self.under.take().map(|page| Overlay::Task(*page));
                        return vec![];
                    }
                    KeyCode::Up => index.saturating_sub(1),
                    KeyCode::Down => (index + 1).min(last),
                    KeyCode::Enter => {
                        self.overlay = self.under.take().map(|page| Overlay::Task(*page));
                        return found
                            .into_iter()
                            .nth(index)
                            .map(|(_, text)| Effect::Copy(text))
                            .into_iter()
                            .collect();
                    }
                    _ => index,
                };
                self.overlay = Some(Overlay::Copy { index });
                vec![]
            }
            Overlay::Plan(mut plan) => {
                let code = if cancel { KeyCode::Esc } else { key.code };
                let run = plan.run;
                match plan.key(code) {
                    Planned::Stay => {
                        self.overlay = Some(Overlay::Plan(plan));
                        vec![]
                    }
                    Planned::Back => self.open(run, false),
                    Planned::Send(action) => {
                        let mut effects = vec![Effect::Send(Request::Objective { run, action })];
                        effects.extend(self.open(run, false));
                        effects
                    }
                }
            }
            Overlay::Task(page) if key.code == KeyCode::Char('?') => {
                self.under = Some(Box::new(page));
                self.overlay = Some(Overlay::Help(0));
                vec![]
            }
            Overlay::Task(mut page) => {
                // Ctrl+C backs out here; it never stops the task being read.
                let code = if cancel { KeyCode::Esc } else { key.code };
                let act = page.key(code);
                let agent = page.report.run.agent.clone();
                let run = page.report.run.id;
                self.overlay = Some(Overlay::Task(page));
                match act {
                    tasks::Act::Stay => vec![],
                    tasks::Act::Context(call) => vec![Effect::Context(run, call)],
                    tasks::Act::Close => {
                        self.overlay = None;
                        vec![]
                    }
                    tasks::Act::Open(run) => self.open(run, false),
                    tasks::Act::Redo(goal) => self.redo(agent, goal),
                    tasks::Act::Auto(run, on) => {
                        let mut effects = vec![Effect::Send(Request::Auto { run, on })];
                        effects.extend(self.open(run, false));
                        effects
                    }
                    tasks::Act::Plan => {
                        if let Some(Overlay::Task(page)) = &self.overlay
                            && let Some(objective) = &page.report.objective
                        {
                            self.overlay = Some(Overlay::Plan(Box::new(Plan::new(objective))));
                        }
                        vec![]
                    }
                    tasks::Act::Talk => {
                        self.overlay = None;
                        self.select(agent)
                    }
                    tasks::Act::Answer => {
                        self.question(Some(run));
                        vec![]
                    }
                    tasks::Act::Stop(run) => vec![Effect::Send(Request::Cancel { run })],
                    tasks::Act::Objective(run, action) => {
                        vec![
                            Effect::Send(Request::Objective { run, action }),
                            Effect::Inspect(run),
                        ]
                    }
                    tasks::Act::Continue(run) => vec![Effect::Send(Request::Continue { run })],
                    tasks::Act::Undo(run) => self.ask_undo(run),
                    tasks::Act::Delete => match self.overlay.take() {
                        Some(Overlay::Task(page)) => self.ask_delete(page),
                        _ => vec![],
                    },
                    tasks::Act::Keep(run) => self
                        .workspace
                        .as_ref()
                        .map(|w| Effect::Keep(w.id, run))
                        .into_iter()
                        .collect(),
                }
            }
            Overlay::Help(skip) => {
                self.overlay = match self.scrolled(skip, key.code) {
                    Some(skip) => Some(Overlay::Help(skip)),
                    None => self.under.take().map(|page| Overlay::Task(*page)),
                };
                vec![]
            }
            Overlay::Review(review) => {
                let code = if cancel { KeyCode::Esc } else { key.code };
                self.review_key(review, code)
            }
            Overlay::Applied(view) => {
                match cancel || key.code == KeyCode::Enter {
                    true => self.uncover(),
                    false => self.overlay = Some(Overlay::Applied(view)),
                }
                vec![]
            }
            Overlay::Undone(_) if cancel || key.code == KeyCode::Enter => match self.under.take() {
                Some(page) => self.open(page.report.run.id, false),
                None => vec![],
            },
            Overlay::Undo(_) | Overlay::Sure(_) if cancel => {
                self.uncover();
                vec![]
            }
            Overlay::Undo(mut asked) => match self.scrolled(asked.skip, key.code) {
                Some(skip) => {
                    asked.skip = skip;
                    self.overlay = Some(Overlay::Undo(asked));
                    vec![]
                }
                None => self.answer_undo(asked, key.code),
            },
            Overlay::Sure(sure) => self.answer_sure(*sure, key.code),
            Overlay::Bypass(_) if cancel => self.permissions(self.selected.clone()),
            Overlay::Palette(finder) if cancel => {
                self.overlay = finder.beneath.map(|page| *page);
                vec![]
            }
            ref other if cancel && !matches!(other, Overlay::Chats(_) | Overlay::Goal { .. }) => {
                vec![]
            }
            Overlay::Status(lines, skip) if key.code == KeyCode::Char('u') => {
                self.prefs.usage = !self.prefs.usage;
                self.usage.forget();
                self.overlay = Some(Overlay::Status(lines, skip));
                vec![Effect::SavePrefs]
            }
            Overlay::Status(lines, skip) => {
                self.overlay = self
                    .scrolled(skip, key.code)
                    .map(|skip| Overlay::Status(lines, skip));
                vec![]
            }
            Overlay::Settings { mut index } => {
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(SETTINGS - 1),
                    KeyCode::Enter | KeyCode::Char(' ') => return self.change_setting(index),
                    _ => {}
                }
                self.overlay = Some(Overlay::Settings { index });
                vec![]
            }
            Overlay::YourName(mut name) => {
                match key.code {
                    KeyCode::Char(c) if name.chars().count() < 32 => name.push(c),
                    KeyCode::Backspace => {
                        name.pop();
                    }
                    KeyCode::Enter => {
                        self.prefs.name = name.trim().to_owned();
                        self.overlay = Some(Overlay::Settings { index: 12 });
                        return vec![Effect::SavePrefs];
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::YourName(name));
                vec![]
            }
            Overlay::TestCommand(mut command) => {
                match key.code {
                    _ if cancel => {
                        self.overlay = Some(Overlay::Settings { index: 2 });
                        return vec![];
                    }
                    KeyCode::Char(c) if command.len() < TEST_COMMAND => command.push(c),
                    KeyCode::Backspace => {
                        command.pop();
                    }
                    KeyCode::Enter => return self.save_test_command(&command),
                    _ => {}
                }
                self.overlay = Some(Overlay::TestCommand(command));
                vec![]
            }
            Overlay::Search(mut service) => {
                match key.code {
                    _ if cancel => {
                        self.overlay = Some(Overlay::Settings { index: 3 });
                        return vec![];
                    }
                    KeyCode::Char(c) if service.len() < TEST_COMMAND => service.push(c),
                    KeyCode::Backspace => {
                        service.pop();
                    }
                    KeyCode::Enter => return self.save_search(&service),
                    _ => {}
                }
                self.overlay = Some(Overlay::Search(service));
                vec![]
            }
            Overlay::Goal {
                goal,
                mut preset,
                mut review,
                mut direct,
            } => {
                match key.code {
                    _ if cancel => {
                        self.composer.set(format!("/goal {goal}"));
                        self.composer.command = true;
                        self.typed();
                        return vec![];
                    }
                    KeyCode::Left => preset = preset.saturating_sub(1),
                    KeyCode::Right => preset = (preset + 1).min(protocol::Preset::ALL.len() - 1),
                    KeyCode::Tab => review = !review,
                    KeyCode::Char('w')
                        if direct || self.workspace.as_ref().is_some_and(|w| w.test.is_some()) =>
                    {
                        direct = !direct;
                    }
                    KeyCode::Char('w') => {
                        self.notice = Some(
                            "writing without review needs a test command; set one in /settings"
                                .to_owned(),
                        );
                    }
                    KeyCode::Enter => {
                        let Some(model) = self.model().cloned() else {
                            return vec![];
                        };
                        let mut budget = protocol::Preset::ALL[preset].budget(&model);
                        budget.review = review;
                        budget.edits = direct;
                        return self.send(self.selected.clone(), None, &goal, Some(budget));
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Goal {
                    goal,
                    preset,
                    review,
                    direct,
                });
                vec![]
            }
            Overlay::ConfirmShutdown => {
                if key.code == KeyCode::Enter {
                    self.notice = Some("stopping…".to_owned());
                    return vec![Effect::Shutdown];
                }
                self.overlay = Some(Overlay::ConfirmShutdown);
                vec![]
            }
            Overlay::History {
                mut query,
                mut index,
            } => {
                let found = crate::tui::runs::listed(self, &query);
                let chosen = found.get(index).and_then(|item| item.run(self));
                match key.code {
                    KeyCode::Up => index = index.saturating_sub(1),
                    KeyCode::Down => index = (index + 1).min(found.len().saturating_sub(1)),
                    KeyCode::Char(c) => {
                        query.push(c);
                        index = 0;
                    }
                    KeyCode::Backspace => {
                        query.pop();
                        index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::History { query, index });
                match chosen {
                    Some(run) if key.code == KeyCode::Enter => self.open(run, false),
                    _ => vec![],
                }
            }
            Overlay::Permissions(mut page) => {
                let bypass = self.bypass_on(&page.agent);
                let ask = page.key(key.code, &self.agents, bypass);
                let agent = page.agent.clone();
                self.overlay = Some(Overlay::Permissions(page));
                match ask {
                    Ask::Nothing => vec![],
                    Ask::Show(agent) => vec![Effect::Permissions {
                        agent,
                        change: None,
                    }],
                    Ask::Change(tool, permission) => {
                        let ended = (tool == "edit_files" && agent == self.selected)
                            .then(|| self.end_bypass())
                            .flatten();
                        let change = Some((tool, permission));
                        ended
                            .into_iter()
                            .chain([Effect::Permissions { agent, change }])
                            .collect()
                    }
                    Ask::Bypass if self.bypassing() => {
                        self.notice = Some("Bypass is off".to_owned());
                        self.end_bypass().into_iter().collect()
                    }
                    Ask::Bypass => {
                        self.overlay = Some(Overlay::Bypass(None));
                        vec![]
                    }
                }
            }
            Overlay::Bypass(chosen) => {
                if key.code != KeyCode::Enter || chosen.is_none() {
                    if key.code == KeyCode::Enter {
                        self.notice = Some(changes::PICK.to_owned());
                    }
                    self.overlay = Some(Overlay::Bypass(changes::choose(key.code, chosen)));
                    return vec![];
                }
                if chosen == Some(true) {
                    return self.start_bypass();
                }
                self.permissions(self.selected.clone())
            }
            Overlay::Undone(view) => {
                self.overlay = Some(Overlay::Undone(view));
                vec![]
            }
            Overlay::Chats(mut chats) => {
                let act = chats.key(key.code, key.modifiers);
                let (query, archived) = (chats.query.clone(), chats.archived);
                self.overlay = Some(Overlay::Chats(chats));
                match act {
                    chats::Act::Stay => vec![],
                    chats::Act::Close => {
                        self.overlay = None;
                        vec![]
                    }
                    chats::Act::Load => vec![Effect::Chats {
                        query,
                        archived,
                        change: None,
                    }],
                    chats::Act::New => {
                        self.overlay = None;
                        self.new_conversation()
                    }
                    chats::Act::Resume(session) => self.resume(&session),
                    chats::Act::Change(session, change) => vec![Effect::Chats {
                        query,
                        archived,
                        change: Some((session, change)),
                    }],
                }
            }
            Overlay::Question(operation, skip) => {
                let Some(approval) = self.attention.approval(operation) else {
                    return vec![];
                };
                if key.code == KeyCode::Esc {
                    return vec![];
                }
                let shown = self.answerable(approval);
                let letter = attention::answer(approval, key.code, shown);
                if letter.is_none()
                    && !self.offline
                    && let Some(effects) = self.page_answer(operation, key.code)
                {
                    if effects.is_empty() {
                        self.overlay = Some(Overlay::Question(operation, skip));
                    }
                    return effects;
                }
                let Some(decision) = letter.filter(|_| !self.offline) else {
                    let skip = self.scrolled(skip, key.code).unwrap_or(skip);
                    self.overlay = Some(Overlay::Question(operation, skip));
                    return vec![];
                };
                // The daemon accepts one answer; another terminal may already have given it.
                if let Some(activity) = &mut self.attention.activity {
                    activity.approvals.retain(|a| a.operation != operation);
                }
                vec![Effect::Send(Request::Decide {
                    operation,
                    decision,
                })]
            }
            Overlay::Palette(mut finder) => {
                let mut items = finder.items(self);
                match key.code {
                    KeyCode::Enter => {
                        if finder.index >= items.len() {
                            return vec![];
                        }
                        let item = items.swap_remove(finder.index);
                        return self.choose(item, finder);
                    }
                    KeyCode::Tab => finder.next_group(),
                    KeyCode::Up => finder.index = finder.index.saturating_sub(1),
                    KeyCode::Down => {
                        finder.index = (finder.index + 1).min(items.len().saturating_sub(1));
                    }
                    KeyCode::Char(c) => {
                        finder.input.push(c);
                        finder.index = 0;
                    }
                    KeyCode::Backspace => {
                        if finder.input.pop().is_none() {
                            self.overlay = finder.beneath.map(|page| *page);
                            return vec![];
                        }
                        finder.index = 0;
                    }
                    _ => {}
                }
                self.overlay = Some(Overlay::Palette(finder));
                vec![]
            }
            Overlay::NewAgent(mut form) => {
                let mut effects = vec![];
                match key.code {
                    KeyCode::Char(c) => {
                        if let Some(text) = form.text() {
                            text.push(c);
                        }
                    }
                    KeyCode::Backspace => {
                        if let Some(text) = form.text() {
                            text.pop();
                        }
                    }
                    KeyCode::Tab | KeyCode::Down => form.step(true),
                    KeyCode::BackTab | KeyCode::Up => form.step(false),
                    KeyCode::Left if form.field == Field::Creature => form.turn(false),
                    KeyCode::Right if form.field == Field::Creature => form.turn(true),
                    KeyCode::Enter if form.field == Field::Name => form.field = Field::Purpose,
                    KeyCode::Enter => effects = self.create(&mut form),
                    _ => {}
                }
                self.overlay = Some(Overlay::NewAgent(form));
                effects
            }
        }
    }

    pub(super) fn choose(&mut self, item: Item, mut finder: Box<Finder>) -> Vec<Effect> {
        let beneath = finder.beneath.take().map(|page| *page);
        if matches!(item, Item::Key(_) | Item::Action(_, _, Some(_))) {
            self.overlay = beneath;
        } else {
            self.under = None;
        }
        match item {
            Item::Key(shortcut) => self.press_shortcut(&shortcut),
            Item::Action(_, _, Some(why)) => {
                self.notice = Some(why.to_owned());
                vec![]
            }
            Item::Action(action, ..) => self.act(action, &finder.input),
            Item::Agent(agent, _) => self.select(agent),
            Item::Session(session) => self.resume(&session),
            Item::Task(run) => {
                self.overlay = Some(Overlay::Palette(finder));
                let effects = self.open(run.id, false);
                if let Some(Overlay::Palette(finder)) = self.overlay.take() {
                    self.back = Some(finder);
                }
                effects
            }
            Item::Memory(memory) => {
                self.show(View::Memory);
                self.memory.reveal(memory.id);
                vec![]
            }
            Item::File(file) => {
                let line = file.line.map_or_else(String::new, |n| format!("#{n}"));
                let path = if file.path.contains(['.', '/']) {
                    file.path
                } else {
                    format!("./{}", file.path)
                };
                self.view = View::Work;
                self.composer.insert(&format!("@{path}{line} "));
                vec![]
            }
        }
    }

    pub(super) fn resume(&mut self, session: &SessionView) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        self.overlay = None;
        let mut effects = self.select(session.agent.clone());
        self.conversation.clear();
        self.steps.reset();
        self.reading.follow();
        effects.push(Effect::Send(Request::ChangeSession {
            workspace,
            session: session.id,
            change: SessionChange::Open,
        }));
        effects
    }

    pub(super) fn change_setting(&mut self, index: usize) -> Vec<Effect> {
        self.overlay = Some(Overlay::Settings { index });
        match index {
            1 => return self.permissions(self.selected.clone()),
            2 => {
                if let Some(workspace) = &self.workspace {
                    let command = workspace.test.clone().unwrap_or_default();
                    self.overlay = Some(Overlay::TestCommand(command));
                }
                return vec![];
            }
            3 => {
                if let Some(workspace) = &self.workspace {
                    let service = workspace.search.clone().unwrap_or_default();
                    self.overlay = Some(Overlay::Search(service));
                }
                return vec![];
            }
            4 => {
                self.overlay = None;
                return self.act("memory", "");
            }
            5 => self.prefs.theme = self.prefs.theme.next(),
            6 => self.prefs.mascot = !self.prefs.mascot,
            7 => self.set_motion(!self.prefs.motion),
            8 => self.prefs.vim = !self.prefs.vim,
            9 => {
                self.overlay = Some(Overlay::Help(0));
                return vec![];
            }
            10 => self.prefs.mouse = !self.prefs.mouse,
            13 => self.prefs.quiet = !self.prefs.quiet,
            14 => self.prefs.everything = !self.prefs.everything,
            11 => return self.act("status", ""),
            12 => {
                self.overlay = Some(Overlay::YourName(self.prefs.name.clone()));
                return vec![];
            }
            _ => {
                self.onboard();
                return vec![Effect::Discover { refresh: false }];
            }
        }
        vec![Effect::SavePrefs]
    }

    pub(super) fn set_motion(&mut self, motion: bool) {
        self.prefs.motion = motion;
        self.pet.still = self.reduced_motion || !motion;
    }

    pub(super) fn create(&mut self, form: &mut NewAgent) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        let avatar = form.avatar();
        let request = AgentName::try_from(form.name.clone()).and_then(|name| {
            let Some(editing) = &form.editing else {
                return Ok(Request::CreateAgent {
                    workspace,
                    name,
                    purpose: Purpose::try_from(form.purpose.clone())?,
                    avatar: form.creature.and(avatar),
                });
            };
            let purpose = (form.purpose != editing.purpose && !form.purpose.is_empty())
                .then(|| Purpose::try_from(form.purpose.clone()))
                .transpose()?;
            Ok(Request::EditAgent {
                workspace,
                name,
                purpose,
                expected: editing.version,
                avatar: form.creature.and(avatar),
            })
        });
        match request {
            Ok(request) => {
                form.error = None;
                vec![Effect::Create {
                    id: form.id,
                    request,
                }]
            }
            Err(error) => {
                form.error = Some(error.to_owned());
                vec![]
            }
        }
    }
}
