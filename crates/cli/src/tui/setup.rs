//! First-run setup: choose where inference happens, pick or download a model, verify, confirm.

use super::app::Effect;
use crate::settings::kind_of;
use crossterm::event::KeyCode;
use protocol::{
    Discovery, Download, Endpoint, EnvVarName, Fit, ModelName, ModelReport, ModelSettings,
    PullProgress, ServerKind,
};

/// The ways to start, as `(title, description)`.
pub(super) const PLACES: [(&str, &str); 4] = [
    ("On this machine", "Use a local model. No API key needed."),
    (
        "Connect a provider",
        "OpenAI, or OpenRouter, which has some free models.",
    ),
    ("Custom endpoint", "Connect your own model server."),
    ("Set up later", "Look around first. Nothing is saved."),
];
/// Provider presets as `(name, endpoint, key variable, note)`. The model is the user's choice.
pub(super) const PROVIDERS: [(&str, &str, &str, &str); 2] = [
    (
        "OpenAI",
        "https://api.openai.com/v1",
        "OPENAI_API_KEY",
        "paid",
    ),
    (
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
        "ids ending :free have daily limits",
    ),
];
pub(super) const FIELDS: [&str; 3] = ["endpoint", "model", "key variable"];
const OLLAMA: &str = "http://127.0.0.1:11434/v1";

#[derive(Clone, Debug)]
pub(super) struct LocalChoice {
    pub server: ServerKind,
    pub endpoint: String,
    pub model: String,
    pub size_bytes: Option<u64>,
    pub recommended: bool,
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
}

impl Item {
    pub(super) fn usable_download(download: &Download) -> bool {
        matches!(download.fit, Fit::Comfortable | Fit::Tight | Fit::Unknown)
    }

    /// Lower sorts first: installed, then downloads that fit, then the rest.
    fn rank(&self) -> u8 {
        match self {
            Self::Installed(c) if c.recommended => 0,
            Self::Installed(c) if c.warning.is_none() => 1,
            Self::Download(d) if d.recommended => 2,
            Self::Installed(_) => 3,
            Self::Download(d) if Self::usable_download(d) => 4,
            Self::Download(_) => 5,
            Self::Remote(_) => 6,
        }
    }
}

pub(super) fn server_name(server: ServerKind) -> &'static str {
    match server {
        ServerKind::Ollama => "Ollama",
        ServerKind::LmStudio => "LM Studio",
        ServerKind::Generic => "Local server",
    }
}

#[derive(Clone, Debug)]
pub(super) enum Step {
    Place {
        index: usize,
    },
    Models {
        index: usize,
    },
    Providers {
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
}

impl Setup {
    pub(super) fn new() -> Self {
        Self {
            step: Step::Place { index: 0 },
            earlier: Vec::new(),
            items: Vec::new(),
            running: Vec::new(),
            discovering: true,
            error: None,
            why: None,
        }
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
        items.sort_by_key(Item::rank);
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
        self.error = Some(error);
        self.discovering = false;
        if matches!(self.step, Step::Verifying | Step::Saving | Step::Confirm(_)) {
            self.back();
        }
    }

    /// Returns false when there is no earlier step.
    pub(super) fn back(&mut self) -> bool {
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
        matches!(self.step, Step::Downloading { .. })
    }

    /// Whether the current step is a list rather than a form.
    pub(super) fn listing(&self) -> bool {
        !matches!(self.step, Step::Form { .. })
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Step::Form { values, field } = &mut self.step {
            values[*field].push_str(text.trim());
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Vec<Effect> {
        match &mut self.step {
            Step::Place { index } => {
                if move_in(index, code, PLACES.len()) || code != KeyCode::Enter {
                    return vec![];
                }
                let next = match *index {
                    0 => Step::Models { index: 0 },
                    1 => Step::Providers { index: 0 },
                    2 => Step::Form {
                        values: Default::default(),
                        field: 0,
                    },
                    _ => return vec![Effect::Later],
                };
                self.forward(next);
            }
            Step::Models { index } => {
                if move_in(index, code, self.items.len()) {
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
                    && let Some(item) = self.items.get(*index).cloned()
                {
                    return self.choose(item);
                }
            }
            Step::Providers { index } => {
                if move_in(index, code, PROVIDERS.len()) {
                    return vec![];
                }
                if code == KeyCode::Enter
                    && let Some((_, endpoint, key, _)) = PROVIDERS.get(*index)
                {
                    let values = [(*endpoint).to_owned(), String::new(), (*key).to_owned()];
                    self.forward(Step::Form { values, field: 1 });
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
                KeyCode::Enter => {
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
                if code == KeyCode::Enter {
                    let settings = report.settings.clone();
                    // A failed save returns to this confirmation.
                    self.forward(Step::Saving);
                    return vec![Effect::Setup(settings)];
                }
            }
            Step::Downloading { .. } | Step::Verifying | Step::Saving => {}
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
                    "Downloads go through Ollama. Install and start it yourself, then press r."
                        .to_owned(),
                );
            }
            Item::Download(model) => self.forward(Step::Offer(model)),
            Item::Remote(_) => {
                self.error = Some(
                    "That model runs in a cloud, not here. Use a custom endpoint if you want it."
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

fn remote_settings(values: &[String; 3]) -> Result<ModelSettings, &'static str> {
    let [endpoint, model, key] = values;
    let key = (!key.trim().is_empty())
        .then(|| EnvVarName::try_from(key.trim().to_owned()))
        .transpose()?;
    let mut settings = ModelSettings::openai(
        ModelName::try_from(model.trim().to_owned())?,
        Endpoint::try_from(endpoint.trim().to_owned())?,
        key,
    );
    if let ModelSettings::OpenaiCompatible { server, .. } = &mut settings {
        *server = kind_of(endpoint.trim());
    }
    Ok(settings)
}
