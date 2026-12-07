//! First-run setup: choose where inference happens, verify it, confirm the workspace.

use super::app::Effect;
use crate::settings::kind_of;
use crossterm::event::KeyCode;
use protocol::{
    Endpoint, EnvVarName, LocalServer, ModelName, ModelReport, ModelSettings, ServerKind,
};

/// Remote choices as `(label, endpoint, key variable)`. The model is always the user's choice.
pub(super) const REMOTE: [(&str, &str, &str); 3] = [
    (
        "Cloud: OpenAI",
        "https://api.openai.com/v1",
        "OPENAI_API_KEY",
    ),
    (
        "Cloud: OpenRouter",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
    ),
    ("Custom endpoint", "", ""),
];
pub(super) const FIELDS: [&str; 3] = ["Endpoint", "Model", "Key variable"];

#[derive(Clone, Debug)]
pub(super) struct LocalChoice {
    pub server: ServerKind,
    pub endpoint: String,
    pub model: String,
    pub detail: String,
}

#[derive(Debug)]
pub(super) enum Step {
    Choose { index: usize },
    Form { values: [String; 3], field: usize },
    Verifying,
    Confirm(ModelReport),
    Saving,
}

#[derive(Debug)]
pub(super) struct Setup {
    pub step: Step,
    pub local: Vec<LocalChoice>,
    pub discovering: bool,
    pub error: Option<String>,
}

impl Setup {
    pub(super) fn new() -> Self {
        Self {
            step: Step::Choose { index: 0 },
            local: Vec::new(),
            discovering: true,
            error: None,
        }
    }

    pub(super) fn discovered(&mut self, servers: Vec<LocalServer>) {
        self.discovering = false;
        self.local.clear();
        let mut recommended = None;
        for server in servers {
            let name = match server.server {
                ServerKind::Ollama => "Ollama",
                ServerKind::LmStudio => "LM Studio",
                ServerKind::Generic => "local",
            };
            // Cloud-hosted entries are not local inference and are not offered here.
            for model in server.models.into_iter().filter(|m| !m.remote) {
                if model.recommended {
                    recommended.get_or_insert(self.local.len());
                }
                let note = if model.recommended {
                    "recommended".to_owned()
                } else {
                    model.note.unwrap_or_default()
                };
                self.local.push(LocalChoice {
                    server: server.server,
                    endpoint: server.endpoint.clone(),
                    detail: format!("{name} {note}"),
                    model: model.name,
                });
            }
        }
        if let (Step::Choose { index }, Some(best)) = (&mut self.step, recommended) {
            *index = best;
        }
    }

    pub(super) fn probed(&mut self, report: ModelReport) {
        // A reply that arrives after the user went back is ignored.
        if matches!(self.step, Step::Verifying) {
            self.step = Step::Confirm(report);
        }
    }

    pub(super) fn failed(&mut self, error: String) {
        self.error = Some(error);
        self.step = Step::Choose { index: 0 };
    }

    /// Returns false when there is no earlier step.
    pub(super) fn back(&mut self) -> bool {
        if matches!(self.step, Step::Choose { .. }) {
            return false;
        }
        self.step = Step::Choose { index: 0 };
        true
    }

    pub(super) fn paste(&mut self, text: &str) {
        if let Step::Form { values, field } = &mut self.step {
            values[*field].push_str(text.trim());
        }
    }

    pub(super) fn key(&mut self, code: KeyCode) -> Vec<Effect> {
        match &mut self.step {
            Step::Choose { index } => {
                let count = self.local.len() + REMOTE.len();
                match code {
                    KeyCode::Up => *index = index.saturating_sub(1),
                    KeyCode::Down => *index = (*index + 1).min(count - 1),
                    KeyCode::Char('r') => {
                        self.discovering = true;
                        return vec![Effect::Discover];
                    }
                    KeyCode::Enter => {
                        let chosen = *index;
                        return self.choose(chosen);
                    }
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
                KeyCode::Enter => {
                    let values = values.clone();
                    return self.verify(remote_settings(&values));
                }
                _ => {}
            },
            Step::Confirm(report) => {
                if code == KeyCode::Enter {
                    let settings = report.settings.clone();
                    self.step = Step::Saving;
                    return vec![Effect::Setup(settings)];
                }
            }
            Step::Verifying | Step::Saving => {}
        }
        vec![]
    }

    fn choose(&mut self, index: usize) -> Vec<Effect> {
        self.error = None;
        if let Some(choice) = self.local.get(index) {
            let settings = local_settings(choice);
            return self.verify(settings);
        }
        if let Some((_, endpoint, key)) = REMOTE.get(index - self.local.len()) {
            let field = usize::from(!endpoint.is_empty());
            self.step = Step::Form {
                values: [(*endpoint).to_owned(), String::new(), (*key).to_owned()],
                field,
            };
        }
        vec![]
    }

    fn verify(&mut self, settings: Result<ModelSettings, &'static str>) -> Vec<Effect> {
        match settings {
            Ok(settings) => {
                self.error = None;
                self.step = Step::Verifying;
                vec![Effect::Probe(settings)]
            }
            Err(error) => {
                self.error = Some(error.to_owned());
                vec![]
            }
        }
    }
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
