use super::*;

impl App {
    pub(in crate::tui) fn intent(&self) -> Intent<'_> {
        intent::read(
            &self.composer,
            self.composer.command,
            self.composer.helper.as_ref(),
            &self.agents,
        )
    }

    pub(in crate::tui) fn submit(&mut self) -> Vec<Effect> {
        let draft = self.composer.to_string();
        if self.hold_key(&draft) {
            return vec![];
        }
        let helper = self.composer.helper.clone();
        match intent::read(&draft, self.composer.command, helper.as_ref(), &self.agents) {
            Intent::Nothing => vec![],
            Intent::Action(line) => self.run_line(line),
            Intent::Switch(agent) => {
                self.composer.set(String::new());
                self.typed();
                self.switch_to(agent)
            }
            Intent::UnknownAgent(name) => {
                self.notice = Some(format!(
                    "no agent named @{name}; start with \\ to send it as text"
                ));
                vec![]
            }
            Intent::Send(text) => self.send(self.selected.clone(), None, text, None),
            Intent::SendTo(agent, text) => self.send(agent, None, text, None),
            Intent::Delegate(helper, text) => {
                self.send(self.selected.clone(), Some(helper), text, None)
            }
            Intent::Now(text) => {
                self.hurried = true;
                self.send(self.selected.clone(), None, text, None)
            }
        }
    }

    pub(super) fn run_line(&mut self, line: &str) -> Vec<Effect> {
        let word = line.split_whitespace().next().unwrap_or_default();
        match ACTIONS.into_iter().find(|(name, _)| *name == word) {
            Some((name, _)) => {
                self.composer.clear();
                self.typed();
                self.act(name, line)
            }
            None => {
                self.notice = Some(format!(
                    "there is no action called /{word}; type / to see them"
                ));
                if word == line {
                    self.composer.clear();
                    self.typed();
                }
                vec![]
            }
        }
    }

    pub(in crate::tui) fn switch_to(&mut self, agent: AgentName) -> Vec<Effect> {
        if agent == self.selected {
            self.notice = Some(format!("you are already talking to @{agent}"));
        }
        self.select(agent)
    }

    pub(in crate::tui) fn send(
        &mut self,
        agent: AgentName,
        helper: Option<AgentName>,
        text: &str,
        objective: Option<protocol::Budget>,
    ) -> Vec<Effect> {
        let now = std::mem::take(&mut self.hurried);
        if self.exploring {
            if self.conversation.is_empty() {
                self.conversation = example::conversation();
                self.view = View::Work;
                self.reading.follow();
                self.notice =
                    Some("example, not live. enter picks a model; your text is kept".to_owned());
                return vec![];
            }
            return self.need_model("Choose a model to send this. Your draft is kept.");
        }
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        if self.sending {
            return vec![];
        }
        let text = match TaskText::try_from(text.to_owned()) {
            Ok(text) => text,
            Err(error) => {
                self.notice = Some(error.to_owned());
                return vec![];
            }
        };
        let request = match helper {
            Some(helper) => Request::Delegate {
                workspace,
                agent: agent.clone(),
                helper,
                text,
            },
            None => Request::Submit {
                workspace,
                agent: agent.clone(),
                text,
                objective,
                now,
            },
        };
        // Retrying an unacknowledged task reuses its id, so it cannot run twice.
        let id = match &self.pending {
            Some(pending) if pending.request == request => pending.id,
            _ => new_request_id(),
        };
        self.pending = Some(Pending {
            id,
            request: request.clone(),
            from: self.selected.clone(),
            draft: self.composer.to_string(),
        });
        self.sending = true;
        let mut effects = if agent == self.selected {
            vec![]
        } else {
            self.select(agent)
        };
        self.home = false;
        effects.push(Effect::Submit { id, request });
        effects
    }

    pub(in crate::tui) fn send_again(&mut self, agent: AgentName, task: &str) -> Vec<Effect> {
        let effects = self.send(agent, None, task, None);
        if let Some(sent) = &mut self.pending {
            sent.draft = String::new();
        }
        effects
    }

    pub(super) fn acknowledged(&mut self) {
        let Some(sent) = self.pending.take() else {
            return;
        };
        let here = sent.from == self.selected;
        let composer = if here {
            Some(&mut self.composer)
        } else {
            self.drafts.get_mut(sent.from.as_str())
        };
        let Some(composer) = composer else {
            return;
        };
        composer.remember(&sent.draft);
        if *composer == sent.draft {
            composer.clear();
            if here {
                self.suggest = Suggest::default();
            }
        }
    }
}
