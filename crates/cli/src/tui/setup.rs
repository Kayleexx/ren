//! First-run setup: choose where inference happens, pick or download a model, verify, confirm.

pub(super) use super::setup_presets::{PLAN, PROVIDERS, matching_providers, missing_variables};
use super::{
    app::Effect,
    picker::{Cost, Row, hosted_settings, models_of, rows},
};
use crate::settings::kind_of;
use crossterm::event::KeyCode;
use protocol::{
    AppSignIn, Discovery, Download, Endpoint, EnvVarName, Fit, HostedProvider, ModelList,
    ModelName, ModelReport, ModelSettings, PullProgress, ServerKind, SignIn, WorkspaceView,
};
use std::fmt;

/// The ways to start, as `(title, description)`.
pub(super) const PLACES: [(&str, &str); 3] = [
    (
        "Use a local model",
        "Runs on this computer. No API key needed.",
    ),
    (
        "Connect a provider",
        "A ChatGPT or Claude plan, Anthropic, OpenAI, Gemini and others.",
    ),
    (
        "Explore first",
        "Look around and see an example. No model or key needed.",
    ),
];

/// A key being typed. It is never printed and never kept in earlier steps.
#[derive(Clone, Default)]
pub(super) struct Hidden(pub String);

impl fmt::Debug for Hidden {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("[redacted]")
    }
}

pub(super) const FIELDS: [&str; 3] = ["web address", "model", "your key is in"];
const OLLAMA: &str = "http://127.0.0.1:11434/v1";

#[derive(Clone, Debug)]
pub(super) struct LocalChoice {
    pub server: ServerKind,
    pub endpoint: String,
    pub model: String,
    pub size_bytes: Option<u64>,
    pub recommended: bool,
    pub tools: Option<bool>,
    pub loaded: bool,
    /// Why this model may disappoint, if there is a reason.
    pub warning: Option<String>,
}

/// One row of the model list.
#[derive(Clone, Debug)]
pub(super) enum Item {
    Installed(LocalChoice),
    Download(Download),
    /// Listed by a local server but computed elsewhere.
    Remote(LocalChoice),
    /// A server the user describes themselves.
    Custom,
}

impl Item {
    pub(super) fn usable_download(download: &Download) -> bool {
        matches!(download.fit, Fit::Comfortable | Fit::Tight | Fit::Unknown)
    }

    fn name(&self) -> &str {
        match self {
            Self::Installed(c) | Self::Remote(c) => &c.model,
            Self::Download(d) => &d.name,
            Self::Custom => "another address",
        }
    }

    pub(super) fn is(&self, used: Option<&ModelSettings>) -> bool {
        let Self::Installed(choice) = self else {
            return false;
        };
        let settings = local_settings(choice.server, &choice.endpoint, &choice.model);
        let used = used.map(ModelSettings::identity);
        settings.is_ok_and(|settings| used == Some(settings.identity()))
    }

    pub(super) fn group(&self) -> &'static str {
        match self {
            Self::Installed(_) => "INSTALLED",
            Self::Download(d) if Self::usable_download(d) => "CAN BE DOWNLOADED",
            Self::Download(_) => "TOO LARGE FOR THIS MACHINE",
            Self::Remote(_) | Self::Custom => "ELSEWHERE",
        }
    }

    /// Lower sorts first: installed, then downloads that fit, then the rest.
    fn rank(&self) -> u8 {
        match self {
            Self::Installed(c) if c.recommended => 0,
            Self::Installed(c) if c.warning.is_none() => 1,
            Self::Installed(_) => 2,
            Self::Download(d) if d.recommended => 3,
            Self::Download(d) if Self::usable_download(d) => 4,
            Self::Download(_) => 5,
            Self::Remote(_) => 6,
            Self::Custom => 7,
        }
    }
}

pub(super) fn server_name(server: ServerKind) -> &'static str {
    match server {
        ServerKind::Ollama => "Ollama",
        ServerKind::LmStudio => "LM Studio",
        ServerKind::ClaudeCode => server.app().unwrap_or_default(),
        ServerKind::Anthropic | ServerKind::Generic | ServerKind::Chatgpt => "Local server",
    }
}

#[derive(Clone, Debug)]
pub(super) enum Step {
    Folder {
        index: usize,
        known: Box<WorkspaceView>,
    },
    Place {
        index: usize,
    },
    Models {
        index: usize,
    },
    Providers {
        filter: String,
        index: usize,
    },
    Key {
        provider: usize,
        key: Hidden,
        named: Option<usize>,
    },
    Connecting {
        provider: usize,
    },
    Plan {
        provider: usize,
        waiting: bool,
        address: Option<String>,
    },
    Paid {
        provider: usize,
        access: HostedProvider,
        list: ModelList,
        index: usize,
        how: bool,
    },
    Hosted {
        provider: usize,
        access: HostedProvider,
        list: ModelList,
        filter: String,
        cost: Cost,
        all: bool,
        index: usize,
    },
    Form {
        values: [String; 3],
        field: usize,
    },
    /// Asking before anything is downloaded.
    Offer(Download),
    Downloading {
        model: Download,
        progress: PullProgress,
    },
    Verifying,
    Confirm(ModelReport),
    Saving,
}

#[derive(Debug)]
pub(super) struct Setup {
    pub step: Step,
    /// Earlier steps, with their selections and typed values.
    earlier: Vec<Step>,
    pub items: Vec<Item>,
    /// The local servers that answered, even with no models.
    pub running: Vec<ServerKind>,
    pub discovering: bool,
    pub error: Option<String>,
    /// What brought the user here, when they were doing something else.
    pub why: Option<&'static str>,
    pub search: Option<String>,
    pub current: Option<ModelSettings>,
    pub recent: Vec<ModelSettings>,
    pub details: bool,
}

impl Setup {
    pub(super) fn new() -> Self {
        Self {
            step: Step::Place { index: 0 },
            earlier: Vec::new(),
            items: vec![Item::Custom],
            running: Vec::new(),
            discovering: true,
            error: None,
            why: None,
            search: None,
            current: None,
            recent: Vec::new(),
            details: false,
        }
    }

    pub(super) fn change(current: Option<ModelSettings>, recent: Vec<ModelSettings>) -> Self {
        Self {
            current,
            recent,
            ..Self::new()
        }
    }

    fn variable_in_use(&self, provider: usize) -> Option<String> {
        let mut models = self.current.iter().chain(&self.recent);
        models.find_map(|model| match model {
            ModelSettings::OpenaiCompatible {
                api_key_env: Some(variable),
                ..
            } if super::picker::provider_of(model) == Some(provider) => {
                Some(variable.as_str().to_owned())
            }
            _ => None,
        })
    }

    pub(super) fn ask_current(&mut self) -> Option<Effect> {
        let current = self.current.as_ref()?;
        if let ModelSettings::OpenaiCompatible {
            server: ServerKind::Ollama | ServerKind::LmStudio,
            ..
        } = current
        {
            self.earlier = vec![Step::Place { index: 0 }];
            self.step = Step::Models { index: 0 };
            return None;
        }
        let provider = super::picker::provider_of(current)?;
        self.earlier = vec![
            Step::Place { index: 1 },
            Step::Providers {
                filter: String::new(),
                index: provider,
            },
        ];
        self.step = Step::Connecting { provider };
        Some(Effect::Connect {
            provider,
            key: Hidden::default(),
            refresh: false,
            variable: self.variable_in_use(provider),
        })
    }

    pub(super) fn shown(&self) -> Vec<&Item> {
        let wanted = self.search.as_deref().unwrap_or_default().to_lowercase();
        self.items
            .iter()
            .filter(|item| item.name().to_lowercase().contains(&wanted))
            .collect()
    }

    pub(super) fn quickest(&self) -> Option<&LocalChoice> {
        let installed = || {
            self.items.iter().filter_map(|item| match item {
                Item::Installed(choice) => Some(choice),
                _ => None,
            })
        };
        installed()
            .find(|c| c.loaded && c.tools == Some(true) && c.warning.is_none())
            .or_else(|| installed().find(|c| c.recommended))
    }

    pub(super) fn discovered(&mut self, found: Discovery) {
        self.discovering = false;
        self.running = found.servers.iter().map(|s| s.server).collect();
        let mut items = Vec::new();
        for server in found.servers {
            let (kind, endpoint) = (server.server, server.endpoint);
            items.extend(server.models.into_iter().map(|m| {
                let choice = LocalChoice {
                    server: kind,
                    endpoint: endpoint.clone(),
                    model: m.name,
                    size_bytes: m.size_bytes,
                    recommended: m.recommended,
                    tools: m.tools,
                    loaded: m.loaded,
                    warning: m.note,
                };
                if m.remote {
                    Item::Remote(choice)
                } else {
                    Item::Installed(choice)
                }
            }));
        }
        items.extend(found.downloads.into_iter().map(Item::Download));
        items.push(Item::Custom);
        let used = self.current.as_ref();
        items.sort_by_key(|item| (!item.is(used), item.rank()));
        self.items = items;
        if let Step::Models { index } = &mut self.step {
            *index = (*index).min(self.items.len().saturating_sub(1));
        }
    }

    /// What was already listed stays usable.
    pub(super) fn discovery_failed(&mut self, error: String) {
        self.discovering = false;
        self.error = Some(error);
    }

    pub(super) fn probed(&mut self, report: ModelReport) {
        // A reply that arrives after the user went back is ignored.
        if matches!(self.step, Step::Verifying) {
            self.step = Step::Confirm(report);
        }
    }

    pub(super) fn listed(&mut self, access: HostedProvider, list: ModelList) {
        if let Step::Connecting { provider }
        | Step::Plan {
            provider,
            waiting: true,
            ..
        } = self.step
        {
            let paid = |now: &AppSignIn| now.kind != SignIn::Plan;
            self.step = if list.sign_in.as_ref().is_some_and(paid) {
                Step::Paid {
                    provider,
                    access,
                    list,
                    index: 0,
                    how: false,
                }
            } else {
                models_of(provider, access, list)
            };
        }
    }

    pub(super) fn signing_in(&mut self, link: String) {
        if let Step::Plan {
            address,
            waiting: true,
            ..
        } = &mut self.step
        {
            *address = Some(link);
        }
    }

    pub(super) fn signed_out(&mut self, result: Result<bool, String>) {
        self.error = Some(match result {
            Ok(true) => "Signed out of ChatGPT.".to_owned(),
            Ok(false) => "Signed out here, but ChatGPT did not confirm it. Remove Ren under \
                          connected apps in your ChatGPT settings."
                .to_owned(),
            Err(error) => error,
        });
    }

    pub(super) fn progressed(&mut self, update: PullProgress) {
        if let Step::Downloading { progress, .. } = &mut self.step {
            *progress = update;
        }
    }

    /// A finished download goes straight on to being checked.
    pub(super) fn downloaded(&mut self, result: Result<(), String>) -> Vec<Effect> {
        let Step::Downloading { model, .. } = &self.step else {
            return vec![];
        };
        let name = model.name.clone();
        self.back();
        match result {
            Ok(()) => {
                self.back();
                let mut effects = self.verify(local_settings(ServerKind::Ollama, OLLAMA, &name));
                effects.push(Effect::Discover { refresh: false });
                effects
            }
            Err(error) => {
                self.error = Some(error);
                vec![]
            }
        }
    }

    /// Returns to the step that led here, keeping what was typed.
    pub(super) fn failed(&mut self, error: String) {
        self.discovering = false;
        if let Step::Plan {
            waiting, address, ..
        } = &mut self.step
        {
            (*waiting, *address) = (false, None);
        }
        if matches!(
            self.step,
            Step::Verifying | Step::Saving | Step::Confirm(_) | Step::Connecting { .. }
        ) {
            self.back();
        }
        self.error = Some(error);
    }

    /// Returns false when there is no earlier step.
    pub(super) fn back(&mut self) -> bool {
        if matches!(self.step, Step::Models { .. }) && self.search.take().is_some() {
            return true;
        }
        match self.earlier.pop() {
            Some(step) => {
                self.step = step;
                self.error = None;
                true
            }
            None => false,
        }
    }

    fn forward(&mut self, next: Step) {
        self.error = None;
        self.earlier.push(std::mem::replace(&mut self.step, next));
    }

    pub(super) fn downloading(&self) -> bool {
        matches!(
            self.step,
            Step::Downloading { .. } | Step::Plan { waiting: true, .. }
        )
    }

    /// Whether the current step is a list rather than a form.
    pub(super) fn listing(&self) -> bool {
        self.search.is_none()
            && !matches!(
                self.step,
                Step::Form { .. } | Step::Providers { .. } | Step::Key { .. } | Step::Hosted { .. }
            )
    }

    pub(super) fn shortcuts(&self) -> Vec<(char, &'static str)> {
        match &self.step {
            Step::Models { .. } => vec![
                ('r', "look again for models here"),
                ('f', "refresh the list of downloads"),
            ],
            Step::Plan {
                waiting: true,
                address: Some(_),
                ..
            } => vec![('c', "copy the sign-in link")],
            Step::Confirm(_) => vec![('d', "show or hide details")],
            _ => Vec::new(),
        }
    }

    pub(super) fn look_for(&mut self, letter: char) -> bool {
        let Step::Models { index } = &mut self.step else {
            return false;
        };
        *index = 0;
        self.search = Some(letter.to_string());
        true
    }

    pub(super) fn paste(&mut self, text: &str) {
        match &mut self.step {
            Step::Form { values, field } => values[*field].push_str(text.trim()),
            Step::Key { key, .. } => key.0.push_str(text.trim()),
            Step::Providers { filter, index } | Step::Hosted { filter, index, .. } => {
                filter.push_str(text.trim());
                *index = 0;
            }
            _ => {}
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Vec<Effect> {
        match &mut self.step {
            Step::Folder { index, known } => {
                if move_in(index, code, 2) || code != KeyCode::Enter {
                    return vec![];
                }
                if *index == 0 {
                    let settings = known.model.clone();
                    self.forward(Step::Saving);
                    return vec![Effect::Setup(settings)];
                }
                self.forward(Step::Place { index: 0 });
            }
            Step::Place { index } => {
                if move_in(index, code, PLACES.len()) || code != KeyCode::Enter {
                    return vec![];
                }
                let next = match *index {
                    0 => Step::Models { index: 0 },
                    1 => Step::Providers {
                        filter: String::new(),
                        index: 0,
                    },
                    _ => return vec![Effect::Later],
                };
                let local = *index == 0;
                self.search = None;
                self.forward(next);
                if local
                    && self.current.is_none()
                    && let Some(choice) = self.quickest().cloned()
                {
                    return self.choose(Item::Installed(choice));
                }
            }
            Step::Models { index } => {
                let wanted = self.search.as_deref().unwrap_or_default().to_lowercase();
                let found: Vec<Item> = self
                    .items
                    .iter()
                    .filter(|item| item.name().to_lowercase().contains(&wanted))
                    .cloned()
                    .collect();
                if let Some(typed) = &mut self.search
                    && search(typed, index, code)
                {
                    return vec![];
                }
                if code == KeyCode::Char('/') {
                    self.search = Some(String::new());
                    *index = 0;
                    return vec![];
                }
                if move_in(index, code, found.len()) {
                    self.error = None;
                    return vec![];
                }
                if let KeyCode::Char(c @ ('r' | 'f')) = code {
                    self.discovering = true;
                    self.error = None;
                    // `r` looks again at this machine; `f` also asks the public registry.
                    return vec![Effect::Discover { refresh: c == 'f' }];
                }
                if code == KeyCode::Enter
                    && let Some(item) = found.get(*index).cloned()
                {
                    return self.choose(item);
                }
            }
            Step::Providers { filter, index } => {
                let matches = matching_providers(filter);
                if move_in(index, code, matches.len()) || search(filter, index, code) {
                    return vec![];
                }
                if code == KeyCode::Enter
                    && let Some(&provider) = matches.get(*index)
                {
                    if PROVIDERS[provider].app().is_some() {
                        self.forward(Step::Connecting { provider });
                        return vec![Effect::Connect {
                            provider,
                            key: Hidden::default(),
                            refresh: true,
                            variable: None,
                        }];
                    }
                    let next = if PROVIDERS[provider].endpoint.is_empty() {
                        custom_form(self.current.as_ref(), &self.recent)
                    } else if PROVIDERS[provider].name == PLAN {
                        plan_step(provider)
                    } else {
                        Step::Key {
                            provider,
                            key: Hidden::default(),
                            named: None,
                        }
                    };
                    self.forward(next);
                }
            }
            Step::Plan {
                waiting: true,
                address,
                ..
            } => {
                if let (KeyCode::Char('c'), Some(address)) = (code, address) {
                    return vec![Effect::Copy(address.clone())];
                }
            }
            Step::Plan { waiting, .. } => match code {
                KeyCode::Enter => {
                    *waiting = true;
                    self.error = None;
                    return vec![Effect::SignIn];
                }
                KeyCode::F(8) => return vec![Effect::SignOut],
                _ => {}
            },
            Step::Key {
                provider,
                key,
                named,
            } => match code {
                KeyCode::Down => {
                    let last = missing_variables(*provider).len().checked_sub(1);
                    *named = last.map(|last| named.map_or(0, |at| (at + 1).min(last)));
                }
                KeyCode::Up => *named = named.and_then(|at| at.checked_sub(1)),
                KeyCode::Char(c) => key.0.push(c),
                KeyCode::Backspace => {
                    key.0.pop();
                }
                KeyCode::Enter => {
                    let provider = *provider;
                    // Taken before the step is remembered, so going back never shows it.
                    let key = std::mem::take(key);
                    let refresh = !key.0.is_empty();
                    let variable = named
                        .and_then(|at| missing_variables(provider).into_iter().nth(at))
                        .or_else(|| self.variable_in_use(provider))
                        .filter(|_| key.0.is_empty());
                    self.forward(Step::Connecting { provider });
                    return vec![Effect::Connect {
                        provider,
                        key,
                        refresh,
                        variable,
                    }];
                }
                _ => {}
            },
            Step::Paid {
                provider,
                access,
                list,
                index,
                how,
            } => {
                if (!*how && move_in(index, code, 2)) || code != KeyCode::Enter {
                    return vec![];
                }
                let provider = *provider;
                if *how {
                    self.step = Step::Connecting { provider };
                    return vec![Effect::Connect {
                        provider,
                        key: Hidden::default(),
                        refresh: true,
                        variable: self.variable_in_use(provider),
                    }];
                }
                if *index == 0 {
                    *how = true;
                } else {
                    let next = models_of(provider, access.clone(), list.clone());
                    self.forward(next);
                }
            }
            Step::Hosted {
                provider,
                access,
                list,
                filter,
                cost,
                all,
                index,
            } => {
                let typed = filter.clone();
                let found = rows(
                    (&self.current, &self.recent),
                    access,
                    list,
                    (&typed, *cost, *all),
                );
                if move_in(index, code, found.len()) || search(filter, index, code) {
                    self.error = None;
                    return vec![];
                }
                match code {
                    KeyCode::Tab => {
                        *cost = cost.next();
                        *index = 0;
                    }
                    KeyCode::F(key @ (5 | 8)) if access.server == ServerKind::Chatgpt => {
                        let again = key == 5;
                        self.step = Step::Plan {
                            provider: *provider,
                            waiting: again,
                            address: None,
                        };
                        return vec![if again {
                            Effect::SignIn
                        } else {
                            Effect::SignOut
                        }];
                    }
                    KeyCode::F(5) => {
                        let provider = *provider;
                        self.step = Step::Connecting { provider };
                        return vec![Effect::Connect {
                            provider,
                            key: Hidden::default(),
                            refresh: true,
                            variable: None,
                        }];
                    }
                    KeyCode::Enter => match found.get(*index) {
                        Some(Row::Rest(_)) => *all = true,
                        Some(Row::Model { id, .. }) => {
                            let settings = hosted_settings(access, list, id);
                            return self.verify(settings);
                        }
                        None => {}
                    },
                    _ => {}
                }
            }
            Step::Form { values, field } => match code {
                KeyCode::Char(c) => values[*field].push(c),
                KeyCode::Backspace => {
                    values[*field].pop();
                }
                KeyCode::Up | KeyCode::BackTab => *field = field.saturating_sub(1),
                KeyCode::Down | KeyCode::Tab => *field = (*field + 1).min(2),
                KeyCode::Enter if *field < 2 => *field += 1,
                KeyCode::Enter if !names_a_variable(values[2].trim()) => {
                    values[2].clear();
                    self.error = Some(
                        "That field takes the name of an environment variable, such as \
                         MODEL_KEY, not the key itself. It was cleared."
                            .to_owned(),
                    );
                }
                KeyCode::Enter => {
                    *field = if Endpoint::try_from(address(&values[0])).is_err() {
                        0
                    } else if ModelName::try_from(values[1].trim().to_owned()).is_err() {
                        1
                    } else {
                        2
                    };
                    let values = values.clone();
                    return self.verify(remote_settings(&values));
                }
                _ => {}
            },
            Step::Offer(model) => {
                if code == KeyCode::Enter {
                    let model = model.clone();
                    let name = model.name.clone();
                    let progress = PullProgress::default();
                    self.forward(Step::Downloading { model, progress });
                    return vec![Effect::Pull(name)];
                }
            }
            Step::Confirm(report) => {
                if code == KeyCode::Char('d') {
                    self.details = !self.details;
                }
                if code == KeyCode::Enter {
                    let settings = report.settings.clone();
                    // A failed save returns to this confirmation.
                    self.forward(Step::Saving);
                    return vec![Effect::Setup(settings)];
                }
            }
            Step::Downloading { .. } | Step::Connecting { .. } | Step::Verifying | Step::Saving => {
            }
        }
        vec![]
    }

    fn choose(&mut self, item: Item) -> Vec<Effect> {
        match item {
            Item::Installed(choice) => {
                let settings = local_settings(choice.server, &choice.endpoint, &choice.model);
                return self.verify(settings);
            }
            Item::Download(model) if !Item::usable_download(&model) => {
                self.error = Some(format!(
                    "{}: {}. Pick one marked recommended.",
                    model.name, model.note
                ));
            }
            Item::Download(_) if !self.running.contains(&ServerKind::Ollama) => {
                self.error = Some(
                    "Downloads go through Ollama. Install and start it yourself, then press alt+r."
                        .to_owned(),
                );
            }
            Item::Download(model) => self.forward(Step::Offer(model)),
            Item::Custom => self.forward(custom_form(self.current.as_ref(), &self.recent)),
            Item::Remote(_) => {
                self.error = Some(
                    "That model runs in a cloud, not here. Use Another address if you want it."
                        .to_owned(),
                );
            }
        }
        vec![]
    }

    fn verify(&mut self, settings: Result<ModelSettings, &'static str>) -> Vec<Effect> {
        match settings {
            Ok(settings) => {
                self.forward(Step::Verifying);
                vec![Effect::Probe(settings)]
            }
            Err(error) => {
                self.error = Some(error.to_owned());
                vec![]
            }
        }
    }
}

fn plan_step(provider: usize) -> Step {
    Step::Plan {
        provider,
        waiting: false,
        address: None,
    }
}

pub(super) fn names_a_variable(text: &str) -> bool {
    text.chars()
        .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        && (text.contains('_') || text.len() < 16)
}

fn custom_form(current: Option<&ModelSettings>, recent: &[ModelSettings]) -> Step {
    let typed = current.into_iter().chain(recent).find_map(|model| {
        let ModelSettings::OpenaiCompatible {
            endpoint,
            name,
            server: ServerKind::Generic,
            api_key_env,
            ..
        } = model
        else {
            return None;
        };
        let variable = api_key_env.as_ref().map(|v| v.as_str().to_owned());
        super::picker::provider_of(model).is_none().then(|| {
            [
                String::from(endpoint.clone()),
                name.as_str().to_owned(),
                variable.unwrap_or_default(),
            ]
        })
    });
    Step::Form {
        values: typed.unwrap_or_default(),
        field: 0,
    }
}

/// Handles typing into a search box; true if the key was used.
fn search(filter: &mut String, index: &mut usize, code: KeyCode) -> bool {
    match code {
        KeyCode::Char(c) => filter.push(c),
        KeyCode::Backspace => {
            filter.pop();
        }
        _ => return false,
    }
    *index = 0;
    true
}

/// Handles list movement; true if the key was one.
fn move_in(index: &mut usize, code: KeyCode, count: usize) -> bool {
    let last = count.saturating_sub(1);
    match code {
        KeyCode::Up => *index = index.saturating_sub(1),
        KeyCode::Down => *index = (*index + 1).min(last),
        KeyCode::PageUp | KeyCode::Home => *index = 0,
        KeyCode::PageDown | KeyCode::End => *index = last,
        _ => return false,
    }
    true
}

fn local_settings(
    server: ServerKind,
    endpoint: &str,
    model: &str,
) -> Result<ModelSettings, &'static str> {
    let mut settings = ModelSettings::openai(
        ModelName::try_from(model.to_owned())?,
        Endpoint::try_from(endpoint.to_owned())?,
        None,
    );
    if let ModelSettings::OpenaiCompatible { server: kind, .. } = &mut settings {
        *kind = server;
    }
    Ok(settings)
}

fn address(typed: &str) -> String {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains("://") {
        return typed.to_owned();
    }
    let here = ["localhost", "127.", "[::1]"]
        .iter()
        .any(|host| typed.starts_with(host));
    let scheme = if here { "http" } else { "https" };
    format!("{scheme}://{typed}")
}

fn remote_settings(values: &[String; 3]) -> Result<ModelSettings, &'static str> {
    let [endpoint, model, key] = values;
    let key = (!key.trim().is_empty())
        .then(|| EnvVarName::try_from(key.trim().to_owned()))
        .transpose()?;
    let endpoint = address(endpoint);
    let mut settings = ModelSettings::openai(
        ModelName::try_from(model.trim().to_owned())?,
        Endpoint::try_from(endpoint.clone())?,
        key,
    );
    if let ModelSettings::OpenaiCompatible { server, .. } = &mut settings {
        *server = kind_of(&endpoint);
    }
    Ok(settings)
}
