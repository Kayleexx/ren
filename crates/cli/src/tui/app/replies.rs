use super::*;

impl App {
    pub(super) fn handle(&mut self, message: Msg) -> Vec<Effect> {
        match message {
            Msg::Key(key) => {
                self.pet.touch();
                self.key(key)
            }
            Msg::Click(click) => self.click(click),
            Msg::Greet => {
                self.pet.touch();
                self.pet.greet();
                self.greeted = self.pet.clock();
                vec![]
            }
            // Pasted text is inserted literally: it never runs a command or confirms anything.
            Msg::Paste(text) => {
                let text = text.replace("\r\n", "\n").replace('\r', "\n");
                match &mut self.overlay {
                    None if self.view == View::Memory => self.memory.paste(&text),
                    None => {
                        self.composer.insert(&text);
                        self.dismiss_suggestions();
                    }
                    Some(Overlay::NewAgent(form)) => {
                        if let Some(field) = form.text() {
                            field.push_str(&text.replace('\n', " "));
                        }
                    }
                    Some(Overlay::Setup(setup)) => setup.paste(&text),
                    Some(Overlay::Plan(plan)) => plan.paste(&text),
                    Some(_) => {}
                }
                vec![]
            }
            // Only ticks while offline, to notice the daemon coming back.
            Msg::Tick => self.refresh().into_iter().collect(),
            Msg::Usage(Ok(sampled)) => {
                if self.usage_visible() {
                    self.quiet = !self.usage.record(sampled);
                } else {
                    self.usage.asked = false;
                    self.quiet = true;
                }
                vec![]
            }
            Msg::Usage(Err(_)) => {
                self.usage.failed(self.pet.now);
                vec![]
            }
            Msg::Changed(Ok(cursor)) => {
                self.watching = false;
                self.cursor = cursor;
                self.refresh().into_iter().chain(self.watch()).collect()
            }
            Msg::Changed(Err(error)) => {
                self.watching = false;
                // A restarted daemon counts from the stored history again.
                self.cursor = EventCursor::START;
                self.failed(&error);
                vec![]
            }
            Msg::Snapshot(Ok(snapshot)) => self.apply(*snapshot),
            Msg::Snapshot(Err(error)) => {
                self.refreshing = false;
                self.failed(&error);
                vec![]
            }
            Msg::Reconnected(result) => {
                match result {
                    Ok(()) => {
                        self.offline = false;
                        self.notice = Some("reconnected".to_owned());
                    }
                    Err(error) => self.notice = Some(error.to_string()),
                }
                if self.workspace.is_none() {
                    vec![Effect::Resolve]
                } else {
                    self.refresh().into_iter().chain(self.watch()).collect()
                }
            }
            Msg::Resolved(Ok(workspace)) => {
                crate::tui::picker::remember(&mut self.prefs.models, &workspace.model);
                self.workspace = Some(workspace);
                if std::mem::take(&mut self.exploring) {
                    self.conversation.clear();
                    self.steps.reset();
                    self.notice = None;
                }
                self.overlay = None;
                self.quit = self.setup_only;
                let saved = [Effect::SavePrefs].into_iter();
                saved.chain(self.refresh()).chain(self.watch()).collect()
            }
            Msg::Resolved(Err(error)) => {
                match &mut self.overlay {
                    Some(Overlay::Setup(setup)) => setup.failed(error.to_string()),
                    _ => self.failed(&error),
                }
                vec![]
            }
            Msg::Submitted(result) => {
                self.sending = false;
                match result {
                    Ok(run) => {
                        // Only now is the task saved, so only now does it leave the composer.
                        self.acknowledged();
                        self.notice = None;
                        self.reading.follow();
                        self.pet.react(Act::Bounce);
                        let mut effects = self.follow(run);
                        effects.extend(self.refresh());
                        effects
                    }
                    Err(error) => {
                        let elsewhere = self
                            .pending
                            .as_ref()
                            .filter(|sent| sent.from != self.selected)
                            .map(|sent| sent.from.clone());
                        if let ClientError::Refused(_) = error {
                            self.pending = None;
                        }
                        self.failed(&error);
                        if let Some(from) = elsewhere {
                            self.notice =
                                Some(format!("not sent: {error}. your text is still in @{from}"));
                        }
                        vec![]
                    }
                }
            }
            Msg::Created(Ok(agent)) => {
                let edited = matches!(
                    &self.overlay,
                    Some(Overlay::NewAgent(form)) if form.editing.is_some()
                );
                self.overlay = None;
                if edited {
                    let saved = format!("saved @{}", agent.name);
                    if let Some(known) = self.agents.iter_mut().find(|a| a.name == agent.name) {
                        *known = agent;
                    }
                    self.notice = Some(saved);
                    return self.refresh().into_iter().collect();
                }
                self.pet.react(Act::Bounce);
                self.pet.say(format!("hi, i'm {}.", agent.name));
                if !self.agents.iter().any(|a| a.name == agent.name) {
                    self.agents.push(agent.clone());
                }
                let created = format!("created @{}", agent.name);
                let effects = self.select(agent.name);
                self.notice = Some(created);
                effects
            }
            Msg::Created(Err(error)) => {
                match &mut self.overlay {
                    Some(Overlay::NewAgent(form)) => {
                        form.error = Some(error.to_string());
                        if matches!(&error, ClientError::Refused(b) if b.kind == ErrorKind::DuplicateName)
                        {
                            form.field = Field::Name;
                            form.id = new_request_id();
                        }
                    }
                    _ => self.failed(&error),
                }
                vec![]
            }
            Msg::Sent(result) => {
                if let Err(error) = result {
                    self.failed(&error);
                }
                self.refresh().into_iter().collect()
            }
            Msg::Priced(known) => known
                .then(|| self.refresh())
                .flatten()
                .into_iter()
                .collect(),
            Msg::Update(run, update) => {
                let now = self.pet.now;
                let before = self.live.entry(run).or_default().doing().to_owned();
                let effects = self.live_update(run, update);
                if let Some(live) = self.live.get_mut(&run)
                    && (live.since.is_none() || live.doing() != before)
                {
                    live.since = Some(now);
                }
                effects
            }
            Msg::FollowEnded(run) => {
                self.following.remove(&run);
                vec![]
            }
            Msg::Status(lines) => {
                // Ignored if the user already closed it.
                if let Some(Overlay::Status(shown, _)) = &mut self.overlay {
                    *shown = lines;
                }
                vec![]
            }
            Msg::Opened(Ok(report)) => {
                let id = report.run.id;
                let wanted = self.awaiting.take_if(|(run, _)| *run == id);
                match &mut self.overlay {
                    // A newer record of the task on screen keeps the reader's place.
                    Some(Overlay::Task(page)) if page.report.run.id == id => {
                        page.helper = page.helper.min(report.children.len().saturating_sub(1));
                        page.confirming &= unfinished(report.run.status);
                        if let Some(kept) = &report.kept {
                            page.kept = Some(Box::new(kept.clone()));
                        }
                        page.report = report;
                    }
                    _ => {
                        // A reply nobody is waiting for any more opens nothing.
                        if let Some((_, stop)) = wanted {
                            let mut page = TaskPage::new(report);
                            page.confirming = stop && unfinished(page.report.run.status);
                            self.overlay = Some(Overlay::Task(page));
                            if std::mem::take(&mut self.lens_wanted) {
                                return vec![Effect::Context(id, None)];
                            }
                        } else if self.peeking == Some(id) {
                            self.peek = Some(Box::new(TaskPage::new(report)));
                        }
                    }
                }
                vec![]
            }
            Msg::Found(query, scope, Ok(found)) => {
                match (&mut self.overlay, scope) {
                    (Some(Overlay::Palette(finder)), SearchScope::Everything)
                        if self.searching == query =>
                    {
                        finder.searched = query;
                        finder.found = *found;
                    }
                    (_, SearchScope::FileNames) if self.suggest.asked.as_ref() == Some(&query) => {
                        self.suggest.files = found
                            .files
                            .into_iter()
                            .map(|f| {
                                if f.path.contains(['.', '/']) {
                                    f.path
                                } else {
                                    format!("./{}", f.path)
                                }
                            })
                            .collect();
                    }
                    _ => {}
                }
                vec![]
            }
            Msg::Chats(query, archived, Ok(list)) => {
                if let Some(Overlay::Chats(chats)) = &mut self.overlay
                    && (chats.query.as_str(), chats.archived) == (query.as_str(), archived)
                {
                    chats.receive(list);
                }
                vec![]
            }
            Msg::Previewed(references, Ok(files)) => {
                if self.preview.0 == references {
                    self.preview.1 = files;
                }
                vec![]
            }
            Msg::Inspected(Ok(inspected)) => {
                if self.inspecting.map(|(run, _)| run) == Some(inspected.report.run.id) {
                    self.inspected = Some(inspected);
                }
                vec![]
            }
            Msg::Edited(Ok(text)) => {
                self.composer.set(text.trim_end().to_owned());
                vec![]
            }
            Msg::Edited(Err(error)) => {
                self.notice = Some(error);
                vec![]
            }
            Msg::Found(.., Err(error))
            | Msg::Chats(.., Err(error))
            | Msg::Previewed(_, Err(error))
            | Msg::Inspected(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Context(Ok(view)) => {
                if let Some(Overlay::Task(page)) = &mut self.overlay
                    && page.report.run.id == view.run
                {
                    page.lens = Some(view);
                    page.scroll = 0;
                }
                vec![]
            }
            Msg::Memory(Ok(loaded)) => {
                if let Some(why) = &loaded.left {
                    self.notice = Some(format!("forgotten, but {}", crate::client::left(why)));
                }
                self.memory.receive(loaded);
                vec![]
            }
            Msg::Memory(Err(error)) => {
                // A refused change leaves the screen behind what is stored.
                self.memory.stale |= matches!(error, ClientError::Refused(_));
                self.failed(&error);
                vec![]
            }
            Msg::Names(text, result) => {
                if let Err(error) = &result {
                    self.failed(error);
                }
                self.memory
                    .named(text, result.ok())
                    .map(|(agent, text)| Effect::Names(agent, text))
                    .into_iter()
                    .collect()
            }
            Msg::Diff(operation, Ok(view)) => {
                self.diffs.insert(operation, Some(view));
                vec![]
            }
            Msg::Diff(_, Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::UndoSeen(run, Ok(view)) => {
                self.undo_seen(run, view);
                vec![]
            }
            Msg::UndoSeen(_, Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Undone(Ok(view)) => {
                let page = match self.overlay.take() {
                    Some(Overlay::Task(page)) => Some(Box::new(page)),
                    None => None,
                    other => {
                        self.overlay = other;
                        self.notice = Some(format!(
                            "undo: {} back as before, {} left alone",
                            view.undone.len(),
                            view.left.len()
                        ));
                        return self.refresh().into_iter().collect();
                    }
                };
                self.under = page;
                self.overlay = Some(Overlay::Undone(Box::new(view)));
                self.refresh().into_iter().collect()
            }
            Msg::Undone(Err(error)) => {
                self.failed(&error);
                self.refresh().into_iter().collect()
            }
            Msg::Drafted(run, Ok(view)) => {
                self.drafted(run, view);
                vec![]
            }
            Msg::Applied(run, Ok(view)) => {
                let again = self.applied(run, view);
                again.into_iter().chain(self.refresh()).collect()
            }
            Msg::Discarded(again, Ok(_)) => {
                let mut effects = self.discarded(again);
                effects.extend(self.refresh());
                effects
            }
            Msg::Drafted(_, Err(error))
            | Msg::Applied(_, Err(error))
            | Msg::Discarded(_, Err(error)) => {
                self.failed(&error);
                self.refresh().into_iter().collect()
            }
            Msg::Deleted(run, Ok(erased)) => self.deleted(run, &erased),
            Msg::Deleted(_, Err(error)) => {
                self.failed(&error);
                self.refresh().into_iter().collect()
            }
            Msg::BypassEnded(id, result) => {
                if self.bypass.take_if(|(held, _)| *held == id).is_some() {
                    self.notice = Some(match result {
                        Ok(()) => "Bypass has ended".to_owned(),
                        Err(error) => format!("Bypass is off: {error}"),
                    });
                }
                vec![]
            }
            Msg::Permissions(agent, result) => {
                match result {
                    Ok(rules) => {
                        if let Some(rule) = rules.iter().find(|r| r.tool == "edit_files")
                            && let Some(known) = self.agents.iter_mut().find(|a| a.name == agent)
                        {
                            known.edits = rule.permission;
                        }
                        if let Some((shown, held)) = &mut self.profile
                            && *shown == agent
                        {
                            *held = Some(rules.clone());
                        }
                        if let Some(Overlay::Permissions(page)) = &mut self.overlay
                            && page.agent == agent
                        {
                            page.rules = Some(rules);
                        }
                    }
                    Err(error) => self.failed(&error),
                }
                vec![]
            }
            Msg::Kept(Ok(views)) => {
                if let Some(Overlay::Task(page)) = &mut self.overlay
                    && let Some(view) = views.into_iter().find(|v| v.run == page.report.run.id)
                {
                    page.kept = Some(Box::new(view));
                    page.scroll = 0;
                }
                vec![]
            }
            Msg::Again(run, Ok(views)) => self.check_again(run, views),
            Msg::Again(_, Err(error)) | Msg::Kept(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Context(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Opened(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Stopped(Ok(())) => {
                self.quit = true;
                vec![]
            }
            Msg::Stopped(Err(error)) => {
                self.failed(&error);
                vec![]
            }
            Msg::Progress(progress) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    setup.progressed(progress);
                }
                vec![]
            }
            Msg::SigningIn(address) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    setup.signing_in(address);
                }
                vec![]
            }
            Msg::SignedOut(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    setup.signed_out(result.map_err(|error| error.to_string()));
                }
                vec![]
            }
            Msg::Pulled(result) => match &mut self.overlay {
                Some(Overlay::Setup(setup)) => setup.downloaded(result.map_err(|e| e.to_string())),
                _ => vec![],
            },
            Msg::Discovered(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok(found) => setup.discovered(found),
                        Err(error) => setup.discovery_failed(error.to_string()),
                    }
                }
                vec![]
            }
            Msg::Listed(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok((access, list)) => setup.listed(access, list),
                        Err(error) => setup.failed(error.to_string()),
                    }
                }
                vec![]
            }
            Msg::Probed(result) => {
                if let Some(Overlay::Setup(setup)) = &mut self.overlay {
                    match result {
                        Ok(report) => setup.probed(report),
                        Err(error) => setup.failed(error.to_string()),
                    }
                }
                vec![]
            }
        }
    }

    pub(super) fn apply(&mut self, snapshot: Snapshot) -> Vec<Effect> {
        self.refreshing = false;
        self.offline = false;
        let stale = std::mem::take(&mut self.stale);
        // A reply for a previously selected agent is stale.
        if snapshot.agent != self.selected {
            return self.refresh().into_iter().collect();
        }
        self.workspace = snapshot.workspace.or(self.workspace.take());
        self.agents = snapshot.agents;
        self.announce(&snapshot.runs);
        self.runs = snapshot.runs;
        let needed = self.attention.needs();
        self.attention.apply(snapshot.activity);
        if self.attention.needs() > needed {
            self.notice = None;
        }
        if let Some(Overlay::Question(operation, _)) = self.overlay
            && self.attention.approval(operation).is_none()
        {
            self.overlay = None;
            self.notice = Some("that question was already answered".to_owned());
        }
        let attention = &self.attention;
        self.diffs
            .retain(|operation, seen| seen.is_some() && attention.approval(*operation).is_some());
        self.notice_moods();
        // Rules and notes may have changed elsewhere; what shows them asks again.
        self.profile = None;
        self.memory.stale = true;
        if self
            .peek
            .as_ref()
            .is_some_and(|p| unfinished(p.report.run.status))
        {
            self.peeking = None;
        }

        // The daemon's record replaces any reason heard earlier on a follow stream.
        for run in &self.runs {
            if let Some(live) = self.live.get_mut(&run.id) {
                live.waiting.clone_from(&run.waiting);
            }
        }
        match snapshot.conversation {
            Some(conversation) => self.conversation = conversation,
            None => {
                let missing = format!("no agent named {}", self.selected);
                let mut effects = self.select(AgentName::main());
                self.notice = Some(missing);
                effects.extend(self.watch());
                return effects;
            }
        }
        self.live.retain(|id, _| {
            self.runs
                .iter()
                .any(|r| r.id == *id && unfinished(r.status))
        });
        let active: Vec<RunId> = self
            .runs
            .iter()
            .filter(|r| r.agent == self.selected && unfinished(r.status))
            .map(|r| r.id)
            .collect();
        let mut effects: Vec<Effect> = active
            .into_iter()
            .flat_map(|run| self.follow(run))
            .collect();
        // An open page follows the records it shows.
        match &self.overlay {
            Some(Overlay::Task(page))
                if unfinished(page.report.run.status) || page.kept.is_some() =>
            {
                effects.push(Effect::Open(page.report.run.id));
            }
            Some(Overlay::Permissions(page)) => effects.push(Effect::Permissions {
                agent: page.agent.clone(),
                change: None,
            }),
            _ => {}
        }
        effects.extend(self.inspect());
        if stale {
            effects.extend(self.refresh());
        }
        effects.extend(self.watch());
        effects
    }

    pub(super) fn announce(&mut self, latest: &[RunView]) {
        let done = latest.iter().find(|run| {
            run.parent.is_none()
                && run.agent != self.selected
                && !unfinished(run.status)
                && self
                    .runs
                    .iter()
                    .any(|old| old.id == run.id && unfinished(old.status))
        });
        let Some(run) = done else {
            return;
        };
        let how = match run.status {
            RunState::Completed if run.ending() == Some(protocol::Ending::NotWorking) => {
                "did not get it working:"
            }
            RunState::Completed if run.ending() == Some(protocol::Ending::Stuck) => {
                "did not finish"
            }
            RunState::Completed if run.ending() == Some(protocol::Ending::NotChecked) => {
                "has a result, not checked, for"
            }
            RunState::Completed if run.ending() == Some(protocol::Ending::Passed) => {
                "has a result, tests pass, for"
            }
            RunState::Completed if run.ending() == Some(protocol::Ending::Done) => {
                "has a result, old tests still fail, for"
            }
            RunState::Completed => "answered",
            RunState::Cancelled => "was stopped on",
            _ => "could not finish",
        };
        let what: String = run.input.chars().take(48).collect();
        self.notice = Some(format!("@{} {how} \"{what}\"  /home shows it", run.agent));
        self.pet.react(Act::Bounce);
    }

    pub(super) fn live_update(&mut self, run: RunId, update: Update) -> Vec<Effect> {
        let live = self.live.entry(run).or_default();
        match update {
            Update::Draft { text } => {
                // The first words wake a cat that dozed off waiting.
                let first = !std::mem::replace(&mut live.answered, true);
                live.draft.push_str(&text);
                if first {
                    self.pet.react(Act::Wake);
                }
            }
            Update::Waiting { reason } => {
                if let Some(known) = self.runs.iter_mut().find(|known| known.id == run) {
                    known.waiting.clone_from(&reason);
                }
                live.waiting = reason;
            }
            // The question itself arrives with the next snapshot.
            Update::Blocked { reason } => {
                live.waiting = Some(reason);
                return self.refresh().into_iter().collect();
            }
            Update::DraftDiscarded { reason } => {
                live.draft.clear();
                if reason.contains(BUSY) {
                    live.busy = live.busy.saturating_add(1);
                }
                let line = format!("retrying: {reason}");
                if live.activity.back() != Some(&line) {
                    live.note(line);
                }
            }
            Update::Tool { call, status } => {
                live.draft.clear();
                match status {
                    ToolStatus::Started => {
                        live.answered = true;
                        if ["read", "list", "search"]
                            .iter()
                            .any(|t| call.starts_with(t))
                        {
                            self.pet.react(Act::Curious);
                        }
                    }
                    ToolStatus::Succeeded => live.note(format!("✓ {call}")),
                    ToolStatus::Failed => live.note(format!("✗ {call}")),
                }
            }
            Update::Finished { run: finished } => {
                match finished.status {
                    RunState::Completed => {
                        self.pet.react(Act::Happy);
                        let took = Duration::from_secs(elapsed(finished.created_at));
                        self.finished = Some((run, took, self.pet.now));
                    }
                    RunState::Failed => self.pet.react(Act::Confused),
                    RunState::Queued
                    | RunState::Running
                    | RunState::Waiting
                    | RunState::Cancelled => {}
                }
                self.live.remove(&run);
                self.notice.take_if(|n| n == CANCELLING);
                return self.refresh().into_iter().collect();
            }
        }
        vec![]
    }
}
