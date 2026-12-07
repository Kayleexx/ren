//! First-run setup: choose where inference happens, pick a model, verify it, confirm.

use super::app::Effect;
use crate::settings::kind_of;
use crossterm::event::KeyCode;
use protocol::{
    Endpoint, EnvVarName, LocalServer, ModelName, ModelReport, ModelSettings, ServerKind,
};

/// The three places a model can run, as `(title, description)`.
pub(super) const PLACES: [(&str, &str); 3] = [
    ("On this machine", "Use a local model. No API key needed."),
    (
        "Connect a provider",
        "OpenAI or OpenRouter, with your API key.",
    ),
    ("Custom endpoint", "Connect your own model server."),
];
/// Provider presets as `(name, endpoint, key variable)`. The model is the user's choice.
pub(super) const PROVIDERS: [(&str, &str, &str); 2] = [
    ("OpenAI", "https://api.openai.com/v1", "OPENAI_API_KEY"),
    (
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
    ),
];
pub(super) const FIELDS: [&str; 3] = ["endpoint", "model", "key variable"];

#[derive(Clone, Debug)]
pub(super) struct LocalChoice {
    pub server: ServerKind,
    pub endpoint: String,
    pub model: String,
    pub recommended: bool,
    /// Why this model may disappoint, if there is a reason.
    pub warning: Option<String>,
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
    Place { index: usize },
    Models { index: usize },
    Providers { index: usize },
    Form { values: [String; 3], field: usize },
    Verifying,
    Confirm(ModelReport),
    Saving,
}

#[derive(Debug)]
pub(super) struct Setup {
    pub step: Step,
    /// Earlier steps, with their selections and typed values.
    earlier: Vec<Step>,
    pub local: Vec<LocalChoice>,
    pub discovering: bool,
    pub error: Option<String>,
}

impl Setup {
    pub(super) fn new() -> Self {
        Self {
            step: Step::Place { index: 0 },
            earlier: Vec::new(),
            local: Vec::new(),
            discovering: true,
            error: None,
        }
    }

    pub(super) fn discovered(&mut self, servers: Vec<LocalServer>) {
        self.discovering = false;
        self.local = servers
            .into_iter()
            .flat_map(|server| {
                let (kind, endpoint) = (server.server, server.endpoint);
                // Cloud-hosted entries are not local inference and are not offered here.
                server
                    .models
                    .into_iter()
                    .filter(|m| !m.remote)
                    .map(move |m| LocalChoice {
                        server: kind,
                        endpoint: endpoint.clone(),
                        model: m.name,
                        recommended: m.recommended,
                        warning: m.note,
                    })
            })
            .collect();
        let best = self.local.iter().position(|c| c.recommended).unwrap_or(0);
        if let Step::Models { index } = &mut self.step {
            *index = best;
        }
    }

    pub(super) fn probed(&mut self, report: ModelReport) {
        // A reply that arrives after the user went back is ignored.
        if matches!(self.step, Step::Verifying) {
            self.step = Step::Confirm(report);
        }
    }

    /// Returns to the step that led here, keeping what was typed.
    pub(super) fn failed(&mut self, error: String) {
        self.error = Some(error);
        if matches!(self.step, Step::Verifying | Step::Saving | Step::Confirm(_)) {
            self.back();
        }
    }

    /// Returns false when there is no earlier step.
    pub(super) fn back(&mut self) -> bool {
        match self.earlier.pop() {
            Some(step) => {
                self.step = step;
                true
            }
            None => false,
        }
    }

    fn forward(&mut self, next: Step) {
        self.error = None;
        self.earlier.push(std::mem::replace(&mut self.step, next));
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Step::Form { values, field } = &mut self.step {
            values[*field].push_str(text.trim());
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Vec<Effect> {
        match &mut self.step {
            Step::Place { index } => {
                if move_in(index, code, PLACES.len()) {
                    return vec![];
                }
                if code == KeyCode::Enter {
                    let next = match *index {
                        0 => Step::Models {
                            index: self.local.iter().position(|c| c.recommended).unwrap_or(0),
                        },
                        1 => Step::Providers { index: 0 },
                        _ => Step::Form {
                            values: Default::default(),
                            field: 0,
                        },
                    };
                    self.forward(next);
                }
            }
            Step::Models { index } => {
                if move_in(index, code, self.local.len()) {
                    return vec![];
                }
                if code == KeyCode::Char('r') {
                    self.discovering = true;
                    return vec![Effect::Discover];
                }
                if code == KeyCode::Enter
                    && let Some(choice) = self.local.get(*index)
                {
                    let settings = local_settings(choice);
                    return self.verify(settings);
                }
            }
            Step::Providers { index } => {
                if move_in(index, code, PROVIDERS.len()) {
                    return vec![];
                }
                if code == KeyCode::Enter
                    && let Some((_, endpoint, key)) = PROVIDERS.get(*index)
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
            Step::Confirm(report) => {
                if code == KeyCode::Enter {
                    let settings = report.settings.clone();
                    // A failed save returns to this confirmation.
                    self.forward(Step::Saving);
                    return vec![Effect::Setup(settings)];
                }
            }
            Step::Verifying | Step::Saving => {}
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
    match code {
        KeyCode::Up => *index = index.saturating_sub(1),
        KeyCode::Down => *index = (*index + 1).min(count.saturating_sub(1)),
        _ => return false,
    }
    true
}

fn local_settings(choice: &LocalChoice) -> Result<ModelSettings, &'static str> {
    let mut settings = ModelSettings::openai(
        ModelName::try_from(choice.model.clone())?,
        Endpoint::try_from(choice.endpoint.clone())?,
        None,
    );
    if let ModelSettings::OpenaiCompatible { server, .. } = &mut settings {
        *server = choice.server;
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
