use protocol::ServerKind;

pub(super) struct Preset {
    pub name: &'static str,
    /// Empty for a server the user describes themselves.
    pub endpoint: &'static str,
    pub variable: &'static str,
    pub note: &'static str,
}

impl Preset {
    pub(super) fn app(&self) -> Option<ServerKind> {
        Some(ServerKind::ClaudeCode).filter(|server| server.app() == Some(self.name))
    }
}

const fn preset(
    name: &'static str,
    endpoint: &'static str,
    variable: &'static str,
    note: &'static str,
) -> Preset {
    Preset {
        name,
        endpoint,
        variable,
        note,
    }
}

pub(super) const PLAN: &str = "ChatGPT plan";

pub(super) const PROVIDERS: [Preset; 11] = [
    preset(
        PLAN,
        "https://api.openai.com/v1",
        "",
        "beta: sign in and use your ChatGPT subscription, no API key",
    ),
    preset(
        "Claude Code",
        "https://claude.ai/code",
        "",
        "beta: your Claude plan, through the app you installed",
    ),
    preset(
        "Anthropic",
        "https://api.anthropic.com/v1",
        "ANTHROPIC_API_KEY",
        "Claude models",
    ),
    preset(
        "OpenAI",
        "https://api.openai.com/v1",
        "OPENAI_API_KEY",
        "GPT models",
    ),
    preset(
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "GEMINI_API_KEY",
        "Gemini models",
    ),
    preset(
        "DeepSeek",
        "https://api.deepseek.com",
        "DEEPSEEK_API_KEY",
        "DeepSeek models",
    ),
    preset(
        "OpenRouter",
        "https://openrouter.ai/api/v1",
        "OPENROUTER_API_KEY",
        "many models, publishes prices, some free",
    ),
    preset(
        "Vercel AI Gateway",
        "https://ai-gateway.vercel.sh/v1",
        "AI_GATEWAY_API_KEY",
        "many models with one key",
    ),
    preset(
        "Groq",
        "https://api.groq.com/openai/v1",
        "GROQ_API_KEY",
        "open models, online",
    ),
    preset(
        "Mistral",
        "https://api.mistral.ai/v1",
        "MISTRAL_API_KEY",
        "Mistral models",
    ),
    preset(
        "Another address",
        "",
        "",
        "your own OpenAI-compatible server",
    ),
];

pub(super) fn matching_providers(filter: &str) -> Vec<usize> {
    let filter = filter.to_lowercase();
    (0..PROVIDERS.len())
        .filter(|i| {
            let Preset { name, note, .. } = &PROVIDERS[*i];
            name.to_lowercase().contains(&filter) || note.to_lowercase().contains(&filter)
        })
        .collect()
}

fn env_names() -> impl Iterator<Item = String> {
    std::env::vars_os()
        .filter(|(_, value)| !value.is_empty())
        .filter_map(|(name, _)| name.into_string().ok())
}

pub(super) fn lookalikes(provider: usize, names: impl Iterator<Item = String>) -> Vec<String> {
    let preset = &PROVIDERS[provider];
    let usual = preset.variable.trim_end_matches("_API_KEY");
    let brand = preset.name.split(' ').next().unwrap_or_default();
    let brand = brand.to_ascii_uppercase();
    let mut found: Vec<String> = names
        .filter(|name| name.ends_with("_KEY") || name.ends_with("_TOKEN"))
        .filter(|name| name.contains(usual) || name.contains(&brand))
        .collect();
    found.sort();
    let usual = found.iter().any(|name| name == preset.variable);
    match usual {
        true => Vec::new(),
        false => found,
    }
}

pub(super) fn missing_variables(provider: usize) -> Vec<String> {
    lookalikes(provider, env_names())
}
