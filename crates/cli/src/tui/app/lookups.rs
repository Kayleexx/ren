use super::*;

impl App {
    // Asked for when the shown profile changes, never on a timer.
    pub(super) fn profile_effect(&mut self) -> Option<Effect> {
        if self.view != View::Team || self.overlay.is_some() {
            return None;
        }
        let agent = self.agents.get(self.team_index)?.name.clone();
        if self
            .profile
            .as_ref()
            .is_some_and(|(shown, _)| *shown == agent)
        {
            return None;
        }
        self.workspace.as_ref()?;
        self.profile = Some((agent.clone(), None));
        self.greeted = self.pet.clock();
        Some(Effect::Permissions {
            agent,
            change: None,
        })
    }

    /// Memory is read only while it is on screen.
    pub(super) fn memory_effect(&mut self) -> Option<Effect> {
        if self.memory.graph_reader.as_ref() != Some(&self.selected) {
            self.memory.graph_reader = Some(self.selected.clone());
            self.memory.stale = true;
        }
        let changed = self.memory.stale || self.memory.unpeeked();
        let shown = matches!(self.view, View::Memory | View::Team);
        let wanted = shown && changed && self.workspace.is_some();
        wanted.then(|| {
            self.memory.stale = false;
            self.memory.looked();
            Effect::Memory(self.memory.ask(None))
        })
    }

    pub(super) fn peek_effect(&mut self) -> Option<Effect> {
        let (query, index) = match &self.overlay {
            None if self.view == View::Runs => ("", self.run_index),
            Some(Overlay::History { query, index }) => (query.as_str(), *index),
            _ => return None,
        };
        let run = crate::tui::runs::listed(self, query)
            .get(index)?
            .run(self)?;
        if self.peeking == Some(run) {
            return None;
        }
        self.peeking = Some(run);
        Some(Effect::Open(run))
    }

    pub(super) fn lookups(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.workspace.is_none() {
            return effects;
        }
        effects.extend(self.diff_effects());
        let goal = matches!(self.overlay, Some(Overlay::Goal { .. }));
        if goal && !self.pricing && self.price() == protocol::Price::Unknown {
            let provider = self.model().and_then(ModelSettings::listed_by);
            effects.extend(provider.map(|(from, name)| Effect::Prices(from, name)));
        }
        self.pricing = goal;
        let query = match &self.overlay {
            Some(Overlay::Palette(finder)) => Some(finder.query(self)),
            _ => None,
        };
        if let Some(query) = query
            && !self.search_running
            && query != self.searching
        {
            self.searching.clone_from(&query);
            if !query.is_empty() {
                self.search_running = true;
                effects.push(Effect::Search {
                    query,
                    scope: SearchScope::Everything,
                });
            }
        }
        if let Some(Trigger::Mention { query, .. }) = self.trigger() {
            let query = query.split('#').next().unwrap_or_default().to_owned();
            if self.suggest.asked.as_ref() != Some(&query) {
                self.suggest.asked = Some(query.clone());
                effects.push(Effect::Search {
                    query,
                    scope: SearchScope::FileNames,
                });
            }
        }
        let references = self.composer.references();
        if references != self.preview.0 {
            self.preview = (references.clone(), Vec::new());
            if !references.is_empty() {
                effects.push(Effect::Preview(references));
            }
        }
        effects
    }

    pub(super) fn inspect(&mut self) -> Option<Effect> {
        let latest = self.latest();
        let running = latest.is_some_and(|(_, status)| unfinished(status));
        if latest == self.inspecting && !running {
            return None;
        }
        self.inspecting = latest;
        if latest.is_none() {
            self.inspected = None;
        }
        latest.map(|(run, _)| Effect::Inspect(run))
    }
}
