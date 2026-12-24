use super::*;

/// Palette actions as `(command, description)`.
pub(super) const CANCELLING: &str = "cancelling…";

pub(in crate::tui) const ACTIONS: [(&str, &str); 34] = [
    (
        "goal",
        "long work: approve a budget once and ren keeps going",
    ),
    ("inspect", "what the latest task did"),
    ("home", "the lounge: all your agents"),
    ("new", "create an agent: new <name> <purpose>"),
    ("ask", "give another agent part of your task"),
    ("now", "answer a message before the current task goes on"),
    ("switch", "switch agent"),
    ("conversation", "start a new conversation"),
    (
        "sessions",
        "previous conversations: resume, rename, archive",
    ),
    ("context", "what the latest task was given"),
    ("agents", "open or collapse the sidebar"),
    ("usage", "cpu and memory of Ren and its daemon"),
    ("attach", "add a workspace file to your message"),
    ("editor", "write your message in your editor"),
    ("cancel", "stop the running task"),
    ("work", "open Work"),
    ("team", "open Team"),
    (
        "runs",
        "open Runs: what each task did and what was repaired",
    ),
    ("memory", "open Memory"),
    ("settings", "theme, mascot, keys, provider and privacy"),
    ("model", "change the model for this workspace"),
    ("history", "search tasks: inspect, resume or stop"),
    ("resume", "unfinished tasks: watch or stop"),
    ("permissions", "what each agent may do"),
    ("approvals", "answer what agents are asking"),
    (
        "activity",
        "what needs you, what is running and what finished",
    ),
    ("inbox", "what happened while you were away"),
    ("status", "daemon, model and this machine"),
    ("help", "keys and commands"),
    ("quiet", "stop or resume mascot motion"),
    ("copy", "copy an answer or a code block"),
    ("raw", "show answers as written or rendered"),
    ("detach", "leave; work keeps running"),
    ("shutdown", "stop the background daemon and leave"),
];

/// The key that does the same as an action.
pub(in crate::tui) fn shortcut(action: &str) -> &'static str {
    match action {
        "cancel" => "ctrl+c",
        "approvals" => "ctrl+a",
        "detach" => "ctrl+d",
        "help" => "?",
        "copy" => "ctrl+y",
        "raw" => "ctrl+r",
        "agents" => "ctrl+t",
        "runs" => "ctrl+l",
        "editor" => "ctrl+e",
        "attach" => "@",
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
        "inspect" => "steps tools helpers repair details",
        "conversation" => "new chat session thread clear",
        "sessions" => "chats threads history find previous resume rename archive",
        "context" => "tokens lens what it saw inputs memory files",
        "agents" => "team sidebar list helpers tree rail",
        "usage" => "resources gauge cpu memory ram load",
        "attach" => "file reference include",
        "editor" => "long prompt compose vim",
        "cancel" => "stop interrupt abort",
        "history" => "tasks find previous work runs",
        "memory" => "notes knowledge remember correct forget",
        "model" => "provider change llm",
        "permissions" => "allow deny access rules",
        "activity" => "inbox notifications news history runs resume previous work",
        "status" => "doctor runtime health",
        "detach" => "quit exit leave",
        _ => "",
    }
}

const OLDER: [&str; 5] = ["inbox", "runs", "history", "resume", "inspect"];

pub(super) fn matching_actions(input: &str) -> Vec<(&'static str, &'static str)> {
    let word = input.split_whitespace().next().unwrap_or("");
    // Names that start with the word come first, then descriptions that mention it.
    let offered = || {
        ACTIONS
            .into_iter()
            .filter(|(name, _)| !OLDER.contains(name) || *name == word)
    };
    let named = offered().filter(|(name, _)| name.starts_with(word));
    let described = offered().filter(|(name, about)| {
        !name.starts_with(word) && (about.contains(word) || aliases(name).contains(word))
    });
    named.chain(described).collect()
}

impl App {
    pub(in crate::tui) fn actions(&self, input: &str) -> Vec<(&'static str, &'static str)> {
        let mut actions = matching_actions(input);
        actions.retain(|(name, _)| self.refusal(name).is_none());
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
            "approvals" => {
                (self.attention.needs() == 0).then(|| match attention::postponed(self).is_empty() {
                    true => "nothing is being asked",
                    false => "you put it off; find it in /activity",
                })
            }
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
        let effects = self.select(agent);
        self.overlay = Some(Overlay::Goal {
            goal,
            preset: 1,
            review: false,
        });
        effects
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
            "approvals" => return self.next_need(),
            "goal" => {
                let goal = input
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, rest)| rest.trim());
                if self.exploring {
                    return self.need_model("Choose a model to start an objective.");
                }
                if goal.is_empty() {
                    self.view = View::Work;
                    self.composer.set("/goal ".to_owned());
                    self.composer.command = true;
                    self.typed();
                    self.notice = Some("say what the objective is after /goal".to_owned());
                    return vec![];
                }
                self.overlay = Some(Overlay::Goal {
                    goal: goal.to_owned(),
                    preset: 1,
                    review: false,
                });
            }
            "activity" | "inbox" => {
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
            "attach" => {
                self.view = View::Work;
                self.begin_mention(false);
            }
            "inspect" => {
                if let Some((run, _)) = self.latest() {
                    return self.open(run, false);
                }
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
            "sessions" => {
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
            "agents" => {
                if self.wide.get() && self.view == View::Work {
                    self.prefs.rail = !self.prefs.rail;
                    return vec![Effect::SavePrefs];
                }
                self.show(View::Team);
            }
            "usage" => {
                self.prefs.usage = !self.prefs.usage;
                self.usage.forget();
                return vec![Effect::SavePrefs];
            }
            "editor" => {
                self.view = View::Work;
                return vec![Effect::Edit(self.composer.to_string())];
            }
            "conversation" => {
                if let Some(workspace) = self.workspace.as_ref().map(|w| w.id) {
                    self.view = View::Work;
                    self.conversation.clear();
                    self.steps.reset();
                    return vec![Effect::Send(Request::NewSession {
                        workspace,
                        agent: self.selected.clone(),
                    })];
                }
            }
            "cancel" => {
                return match self.active_run().map(|r| r.id) {
                    Some(run) => vec![Effect::Send(Request::Cancel { run })],
                    None => self.interrupt(),
                };
            }
            "work" => self.show(View::Work),
            "team" => self.show(View::Team),
            "runs" => {
                let shown = (self.view == View::Work).then(|| self.latest()).flatten();
                self.show(View::Runs);
                if let Some((run, _)) = shown {
                    self.run_index = crate::tui::runs::listed(self, "")
                        .iter()
                        .position(|item| item.run(self) == Some(run))
                        .unwrap_or(0);
                    return self.open(run, false);
                }
            }
            "memory" => self.show(View::Memory),
            "settings" => self.overlay = Some(Overlay::Settings { index: 0 }),
            "model" => {
                self.onboard();
                return vec![Effect::Discover { refresh: false }];
            }
            "history" | "resume" => {
                let mut query: String = arguments.collect::<Vec<_>>().join(" ");
                if action == "resume" {
                    query = format!("unfinished {query}");
                }
                self.overlay = Some(Overlay::History { query, index: 0 });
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
            "quiet" => {
                self.set_motion(!self.prefs.motion);
                let state = if self.prefs.motion { "on" } else { "off" };
                self.notice = Some(format!("mascot motion {state}"));
                return vec![Effect::SavePrefs];
            }
            "detach" => self.quit = true,
            "shutdown" => self.overlay = Some(Overlay::ConfirmShutdown),
            _ => {}
        }
        vec![]
    }
}
