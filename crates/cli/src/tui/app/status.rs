use super::*;

const SEVERAL: usize = 3;

impl App {
    pub(in crate::tui) fn pet_facts(&self) -> Facts {
        let setup = match &self.overlay {
            Some(Overlay::Setup(setup)) => Some(setup),
            _ => None,
        };
        let active = self.active_run();
        let silent = active.is_some_and(|run| {
            !self.live.get(&run.id).is_some_and(|l| l.answered)
                && elapsed(run.created_at) >= SLOW_AFTER
        });
        Facts {
            lost: self.offline || setup.is_some_and(|s| s.error.is_some()),
            working: active.is_some() && self.waits().is_none(),
            listening: setup.is_some()
                || !self.composer.is_empty()
                || !self.attention.approvals().is_empty(),
            slow: silent && self.waits().is_none(),
        }
    }

    pub(in crate::tui) fn waits(&self) -> Option<&'static str> {
        if self.pending_here().is_some() {
            return Some("i'm waiting for your answer.");
        }
        (self.attention.needs() > 0).then_some("something is waiting for you: ctrl+a")
    }

    pub(in crate::tui) fn shows(&self, view: View) -> bool {
        let used = |tool: &str| {
            let mut calls = self.conversation.iter().flat_map(|m| &m.tools);
            calls.any(|call| call.starts_with(tool))
        };
        self.prefs.everything
            || self.view == view
            || match view {
                View::Work | View::Team => true,
                View::Memory => {
                    self.attention.proposals() > 0 || used("remember") || used("recall_memory")
                }
                View::Runs => {
                    let own = self.runs.iter().filter(|run| run.parent.is_none()).count();
                    own >= SEVERAL
                        || own < self.runs.len()
                        || self.attention.needs() > self.attention.approvals().len()
                }
            }
    }

    pub(in crate::tui) fn payer_changed(&self) -> Option<&str> {
        let ModelSettings::OpenaiCompatible {
            server,
            sign_in: Some(agreed),
            ..
        } = self.model()?
        else {
            return None;
        };
        let latest = self
            .runs
            .iter()
            .find(|run| run.agent == self.selected && run.parent.is_none())?;
        let (said, before) = latest
            .error
            .as_deref()
            .filter(|_| latest.status == RunState::Failed)?
            .split_once(", not ")?;
        let same = before.starts_with(&format!("{} as you agreed", server.paid_by(*agreed)));
        let from = said.find(server.app()?)?;
        same.then(|| &said[from..])
    }

    pub(in crate::tui) fn model_of(&self, agent: &AgentName) -> Option<&ModelSettings> {
        let own = self.agents.iter().find(|a| a.name == *agent);
        own.and_then(|a| a.model.as_ref())
            .map(|own| &own.settings)
            .or(self.workspace.as_ref().map(|w| &w.model))
    }

    pub(in crate::tui) fn model(&self) -> Option<&ModelSettings> {
        self.model_of(&self.selected)
    }

    pub(in crate::tui) fn price(&self) -> protocol::Price {
        let own = self
            .agents
            .iter()
            .find(|agent| agent.name == self.selected && agent.model.is_some());
        own.map(|agent| agent.price)
            .or_else(|| self.workspace.as_ref().map(|w| w.price))
            .unwrap_or_default()
    }

    /// Why the local model looks unable to keep up with the shown task, from what was observed.
    pub(in crate::tui) fn struggling(&self) -> Option<&'static str> {
        let local = self.model().is_some_and(|model| {
            matches!(model, ModelSettings::OpenaiCompatible { .. }) && model.is_local()
        });
        let run = self
            .active_run()
            .filter(|r| local && r.status == RunState::Running && r.waiting.is_none())?;
        let silent = !self.live.get(&run.id).is_some_and(|l| l.answered);
        let age = elapsed(run.created_at);
        if self.pet.strained {
            Some("memory is nearly full")
        } else if silent && age.min(self.pet.watched()) >= SILENT_TOO_LONG {
            Some("the local model has not replied for over a minute")
        } else if age >= RUNNING_TOO_LONG {
            Some("this task has been running a long time")
        } else {
            None
        }
    }

    // Idle creatures hold still once the user has been away a while.
    pub(in crate::tui) fn avatar_clock(&self, mood: Mood) -> Option<u64> {
        self.pet
            .clock()
            .filter(|_| mood.busy() || !self.pet.dozing())
    }

    pub(in crate::tui) fn mood_began(&self, name: &AgentName) -> Option<u64> {
        self.moods.get(name.as_str()).and_then(|(_, at)| *at)
    }

    pub(super) fn notice_moods(&mut self) {
        let now = self.pet.clock();
        let current: Vec<(AgentName, Mood)> = self
            .agents
            .iter()
            .map(|agent| (agent.name.clone(), self.mood(agent)))
            .collect();
        for (name, mood) in current {
            let seen = self
                .moods
                .entry(name.as_str().to_owned())
                .or_insert((mood, None));
            if seen.0 != mood {
                *seen = (mood, now);
            }
        }
    }

    pub(in crate::tui) fn mood(&self, agent: &AgentView) -> Mood {
        if self.attention.waits_on(&agent.name) {
            return Mood::Waiting;
        }
        if let Some(run) = self.current_run(&agent.name) {
            return match run.status {
                RunState::Running => Mood::Working,
                _ => Mood::Waiting,
            };
        }
        let latest = self.runs.iter().find(|r| r.agent == agent.name);
        match latest {
            Some(run) if run.status == RunState::Failed => Mood::Failed,
            Some(run)
                if run.status == RunState::Completed
                    && !run.outdated
                    && !crate::tui::tasks::undone(run)
                    && matches!(
                        run.ending(),
                        None | Some(protocol::Ending::Passed | protocol::Ending::NothingChanged)
                    )
                    && elapsed(run.created_at) < DONE_FOR =>
            {
                Mood::Done
            }
            _ if matches!(agent.status, AgentState::Resting | AgentState::Disabled) => {
                Mood::Sleeping
            }
            _ => Mood::Resting,
        }
    }

    pub(in crate::tui) fn face(&self, theme: &Theme, name: &AgentName) -> Option<Span<'static>> {
        let agent = self.agents.iter().find(|a| a.name == *name)?;
        self.prefs
            .mascot
            .then(|| theme.face(agent.avatar, self.mood(agent), self.pet.clock()))
    }

    pub(in crate::tui) fn copyable(&self) -> Vec<(String, String)> {
        let first = |text: &str| {
            let line = text.lines().find(|l| !l.trim().is_empty());
            line.unwrap_or_default().trim().to_owned()
        };
        let page = self
            .under
            .as_ref()
            .and_then(|page| page.report.run.result.as_deref());
        let talking = page.is_none();
        let drafts = self
            .active_run()
            .filter(|_| talking)
            .and_then(|run| self.live.get(&run.id))
            .map(|live| ("draft", live.draft.as_str()));
        let answers = self
            .conversation
            .iter()
            .rev()
            .filter(|m| talking && m.role == Role::Assistant)
            .map(|m| ("answer", m.content.as_str()));
        let mut found = Vec::new();
        for (kind, text) in page
            .into_iter()
            .map(|text| ("answer", text))
            .chain(drafts)
            .chain(answers)
            .filter(|(_, text)| !text.trim().is_empty())
            .take(COPYABLE)
        {
            found.push((format!("{kind}  {}", first(text)), text.to_owned()));
            for (language, code) in markdown::code_blocks(text) {
                found.push((format!("  code {language}  {}", first(&code)), code));
            }
        }
        found
    }

    /// When the screen next changes by itself, if ever.
    pub(in crate::tui) fn next_frame(
        &self,
        mascot_drawn: bool,
        avatars: Option<Duration>,
    ) -> Option<Duration> {
        let work = self.overlay.is_none() && self.view == View::Work;
        let animated = self.overlay.is_none() && self.view != View::Memory;
        // A speech line expires even where there is no room for the cat.
        let shown = mascot_drawn || self.pet.says().is_some();
        let pet = shown.then(|| self.pet.frame(self.pet_facts()).1).flatten();
        // Elapsed time of running work counts up once a second.
        let clock = (work && self.active_run().is_some()).then_some(Duration::from_secs(1));
        let now = self.pet.now;
        let slide = self
            .slid
            .and_then(|(_, at)| SLIDE.checked_sub(now.saturating_duration_since(at)))
            .filter(|left| !left.is_zero())
            .map(|left| left.min(SLIDE / 3));
        let usage = self
            .usage_visible()
            .then(|| self.usage.due(now))
            .flatten()
            .filter(|wait| !wait.is_zero());
        let pulse = (animated && self.pulsing()).then(|| {
            let into =
                now.saturating_duration_since(self.epoch).as_millis() % motion::TICK.as_millis();
            motion::TICK - Duration::from_millis(into as u64)
        });
        [pet, clock, slide, avatars, usage, pulse]
            .into_iter()
            .flatten()
            .min()
    }

    pub(in crate::tui) fn pulsing(&self) -> bool {
        !self.pet.still
            && !self.pet.strained
            && (self.view != View::Work || !self.conversation.is_empty())
            && self.runs.iter().any(|run| unfinished(run.status))
    }

    pub(in crate::tui) fn spin(&self, theme: &Theme, offset: usize) -> &'static str {
        let frame = motion::frame(self.pet.now, self.epoch);
        motion::spinner(theme.glyphs, frame, offset, self.pet.still)
    }

    pub(in crate::tui) fn usage_visible(&self) -> bool {
        self.prefs.usage
            && self.prefs.rail
            && self.wide.get()
            && self.view == View::Work
            && self.overlay.is_none()
            && !self.conversation.is_empty()
    }

    pub(in crate::tui) fn sample_usage(&mut self) -> Option<Effect> {
        if !self.usage_visible() {
            self.usage.forget();
            return None;
        }
        if self.pet.strained || self.usage.due(self.pet.now) != Some(Duration::ZERO) {
            return None;
        }
        self.usage.asked = true;
        Some(Effect::Usage(self.usage.pid))
    }
}
