use super::*;

/// Palette actions as `(command, description)`.
pub(super) const CANCELLING: &str = "cancelling…";

pub(in crate::tui) const ACTIONS: [(&str, &str); 23] = [
    ("model", "choose who does the thinking"),
    ("chats", "start a new chat or find an old one"),
    ("new", "make another agent: new <name> <purpose>"),
    ("goal", "a bigger job: say yes once and it keeps going"),
    ("home", "all your agents"),
    ("ask", "give another agent part of your task"),
    ("now", "answer a message before the current task goes on"),
    ("switch", "talk to another agent"),
    ("context", "what the model was given for the latest task"),
    ("sidebar", "show or hide the list of agents"),
    ("editor", "write your message in your editor"),
    ("cancel", "stop the running task"),
    ("team", "your agents and what each may do"),
    ("memory", "what Ren remembers"),
    ("settings", "looks, keys, model and privacy"),
    ("permissions", "what each agent may do"),
    (
        "activity",
        "what needs you, what is running and what finished",
    ),
    ("status", "is everything running well"),
    ("help", "keys and commands"),
    ("copy", "copy an answer or a code block"),
    ("raw", "show answers as written or rendered"),
    ("leave", "close this window; work keeps running"),
    ("shutdown", "stop Ren completely, work included"),
];

const FIRST: [&str; 10] = [
    "model", "chats", "new", "goal", "cancel", "settings", "help", "copy", "leave", "activity",
];

/// The key that does the same as an action.
pub(in crate::tui) fn shortcut(action: &str) -> &'static str {
    match action {
        "cancel" => "ctrl+c",
        "leave" => "ctrl+d",
        "help" => "?",
        "copy" => "ctrl+y",
        "raw" => "ctrl+r",
        "sidebar" => "ctrl+t",
        "editor" => "ctrl+e",
        _ => "",
    }
}

pub(super) fn aliases(action: &str) -> &'static str {
    match action {
        "new" => "add agent create",
        "switch" => "talk agent",
        "ask" => "delegate help helper invite",
        "goal" => "objective long project budget autonomous keep going plan",
        "home" => "lounge welcome agents overview",
        "chats" => {
            "sessions new chat conversation threads find previous resume rename archive clear"
        }
        "context" => "tokens lens what it saw inputs memory files",
        "sidebar" => "agents team list helpers tree rail",
        "editor" => "long prompt compose vim",
        "cancel" => "stop interrupt abort",
        "shutdown" => "daemon background quit",
        "memory" => "notes knowledge remember correct forget",
        "model" => "provider change llm",
        "permissions" => "allow deny access rules",
        "activity" => {
            "inbox notifications news history runs resume previous work inspect approvals permission"
        }
        "settings" => "quiet motion animations gauge theme mouse keys test check command",
        "status" => "doctor daemon runtime health usage cpu memory ram",
        "leave" => "detach quit exit",
        _ => "",
    }
}

pub(super) fn matching_actions(input: &str) -> Vec<(&'static str, &'static str)> {
    let word = input.split_whitespace().next().unwrap_or("");
    // Names that start with the word come first, then descriptions that mention it.
    let named = ACTIONS
        .into_iter()
        .filter(|(name, _)| name.starts_with(word));
    let described = ACTIONS.into_iter().filter(|(name, about)| {
        !name.starts_with(word) && (about.contains(word) || aliases(name).contains(word))
    });
    named.chain(described).collect()
}

impl App {
    pub(in crate::tui) fn actions(&self, input: &str) -> Vec<(&'static str, &'static str)> {
        let mut actions = matching_actions(input);
        let few = input.is_empty() && !self.prefs.everything;
        actions.retain(|(name, _)| {
            self.refusal(name).is_none()
                && (!few || FIRST.contains(name))
                && (!few || *name != "activity" || self.shows(View::Runs))
        });
        actions
    }

    pub(in crate::tui) fn unavailable(
        &self,
        input: &str,
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        matching_actions(input)
            .into_iter()
            .filter_map(|(name, about)| Some((name, about, self.refusal(name)?)))
            .collect()
    }

    pub(in crate::tui) fn refusal(&self, action: &str) -> Option<&'static str> {
        match action {
            "cancel" => self.active_run().is_none().then_some("nothing is running"),
            "context" => self.conversation.is_empty().then_some("no task here yet"),
            _ => None,
        }
    }

    pub(in crate::tui) fn redo(&mut self, agent: AgentName, goal: String) -> Vec<Effect> {
        let base = tasks::redone(&goal);
        let running = self.runs.iter().find(|run| {
            run.agent == agent && unfinished(run.status) && tasks::redone(&run.input) == base
        });
        if let Some(run) = running.map(|run| run.id) {
            return self.open(run, false);
        }
        if self.exploring {
            return self.need_model("Choose a model to redo this.");
        }
        self.overlay = None;
        if !self.composer.is_empty() {
            self.notice = Some("send or clear what you typed first".to_owned());
            return vec![];
        }
        let effects = self.select(agent);
        self.view = View::Work;
        self.composer.set(goal);
        self.notice = Some("press enter to ask this again".to_owned());
        effects
    }

    pub(in crate::tui) fn new_conversation(&mut self) -> Vec<Effect> {
        let Some(workspace) = self.workspace.as_ref().map(|w| w.id) else {
            return vec![];
        };
        self.view = View::Work;
        self.conversation.clear();
        self.steps.reset();
        vec![Effect::Send(Request::NewSession {
            workspace,
            agent: self.selected.clone(),
        })]
    }

    pub(in crate::tui) fn latest_task(&mut self) -> Vec<Effect> {
        let shown = (self.view == View::Work).then(|| self.latest()).flatten();
        self.show(View::Runs);
        if let Some((run, _)) = shown {
            self.run_index = crate::tui::runs::listed(self, "")
                .iter()
                .position(|item| item.run(self) == Some(run))
                .unwrap_or(0);
            return self.open(run, false);
        }
        vec![]
    }

    pub(in crate::tui) fn act(&mut self, action: &str, input: &str) -> Vec<Effect> {
        let mut arguments = input.split_whitespace().skip(1);
        match action {
            "new" => {
                let mut form = NewAgent::new();
                form.name = arguments.next().unwrap_or_default().to_owned();
                form.purpose = arguments.collect::<Vec<_>>().join(" ");
                if !form.name.is_empty() {
                    form.field = Field::Purpose;
                }
                return self.new_agent(form);
            }
            "goal" => {
                let goal = input
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, rest)| rest.trim());
                if self.exploring {
                    return self.need_model("Choose a model to start a goal.");
                }
                if goal.is_empty() {
                    self.view = View::Work;
                    self.composer.set("/goal ".to_owned());
                    self.composer.command = true;
                    self.typed();
                    self.notice = Some("say what the goal is after /goal".to_owned());
                    return vec![];
                }
                self.overlay = Some(Overlay::Goal {
                    goal: goal.to_owned(),
                    preset: 1,
                    review: false,
                    direct: false,
                });
            }
            "activity" => {
                self.attention.read = true;
                self.show(View::Runs);
                self.run_index = 0;
                return self
                    .workspace
                    .iter()
                    .map(|w| {
                        Effect::Send(Request::Check {
                            workspace: w.id,
                            run: None,
                        })
                    })
                    .collect();
            }
            "switch" => {
                self.picker(arguments.next().unwrap_or_default().trim_start_matches('@'));
            }
            "home" => {
                self.show(View::Work);
                self.home = true;
                self.tile = None;
            }
            "now" => {
                self.view = View::Work;
                let waiting = self.runs.iter().rev().find(|r| {
                    r.agent == self.selected && r.parent.is_none() && r.status == RunState::Queued
                });
                if let Some(run) = waiting.map(|r| r.id) {
                    return vec![Effect::Send(Request::Hurry { run })];
                }
                self.composer.set("/now ".to_owned());
                self.composer.command = true;
            }
            "ask" => {
                self.view = View::Work;
                let named = arguments
                    .next()
                    .and_then(|name| intent::find(&self.agents, name.trim_start_matches('@')))
                    .filter(|name| *name != self.selected);
                match named {
                    Some(agent) => self.composer.helper = Some(agent),
                    None => self.begin_mention(true),
                }
            }
            "chats" | "sessions" => {
                let query = arguments.collect::<Vec<_>>().join(" ");
                self.overlay = Some(Overlay::Chats(Chats {
                    query: query.clone(),
                    ..Chats::default()
                }));
                return vec![Effect::Chats {
                    query,
                    archived: false,
                    change: None,
                }];
            }
            "context" => {
                if let Some((run, _)) = self.latest() {
                    self.lens_wanted = true;
                    return self.open(run, false);
                }
            }
            "sidebar" => {
                if self.wide.get() && self.view == View::Work {
                    self.prefs.rail = !self.prefs.rail;
                    return vec![Effect::SavePrefs];
                }
                self.show(View::Team);
            }
            "editor" => {
                self.view = View::Work;
                return vec![Effect::Edit(self.composer.to_string())];
            }
            "cancel" => {
                return match self.active_run().map(|r| r.id) {
                    Some(run) => vec![Effect::Send(Request::Cancel { run })],
                    None => self.interrupt(),
                };
            }
            "team" => self.show(View::Team),
            "memory" => self.show(View::Memory),
            "settings" => self.overlay = Some(Overlay::Settings { index: 0 }),
            "model" => {
                let current = self.workspace.as_ref().map(|w| w.model.clone());
                let mut setup = Setup::change(current, self.prefs.models.clone());
                let asked = setup.ask_current();
                self.overlay = Some(Overlay::Setup(Box::new(setup)));
                let look = Effect::Discover { refresh: false };
                return asked.into_iter().chain([look]).collect();
            }
            "permissions" => {
                let named = arguments.next().and_then(|name| {
                    self.agents
                        .iter()
                        .find(|a| a.name.as_str().eq_ignore_ascii_case(name))
                });
                let agent = named.map_or_else(|| self.selected.clone(), |a| a.name.clone());
                return self.permissions(agent);
            }
            "status" => {
                self.overlay = Some(Overlay::Status(vec!["checking…".to_owned()], 0));
                return vec![Effect::Status];
            }
            "help" => self.overlay = Some(Overlay::Help(0)),
            "copy" => {
                if self.copyable().is_empty() {
                    self.notice = Some("nothing to copy yet".to_owned());
                } else {
                    self.overlay = Some(Overlay::Copy { index: 0 });
                }
            }
            "raw" => {
                self.raw = !self.raw;
                let state = if self.raw { "as written" } else { "rendered" };
                self.notice = Some(format!("answers shown {state}"));
            }
            "leave" | "detach" => self.quit = true,
            "shutdown" => self.overlay = Some(Overlay::ConfirmShutdown),
            _ => {}
        }
        vec![]
    }
}
