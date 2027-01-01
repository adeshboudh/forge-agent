//! Providers forge knows how to reach: data, not code.
//!
//! Every entry speaks one of the protocols that we have an adapter for, so adding
//! a provider adds a line and changes no behaviour. Providers with their own protocol (Anthropic's and
//! Gemini's native APIs) need an adapter first; they are not listed.
//!
//! Being here means that forge can talk to it, not that a person is offered it:
//! `released` decides that, by the models we tested ourselves.
//!
//! The base URLs are from each provider's documentation as recalled, and are
//! not yet exercised against a live server. A wrong one shows up as a failed
//! probe at login, which is the point of probing.

/// What its server understands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protocol {
    /// OpenAI's older format, which most others copied.
    Chat,
    /// OpenAI's own newer one.
    Responses,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderInfo {
    /// What is stored and typed: lowercase letters, digits, `-`.
    pub id: &'static str,
    pub name: &'static str,
    pub base_url: &'static str,
    pub protocol: Protocol,
    /// The environment variable that overrides a stored key. `None` for a
    /// server that needs no key (a local Ollama).
    pub key_env: Option<&'static str>,
    /// Only where we already know one. `None` means the user picks.
    pub default_model: Option<&'static str>,
    /// Shown before the key is pasted.
    pub note: Option<&'static str>,
}

pub const CATALOG: &[ProviderInfo] = &[
    ProviderInfo {
        id: "meta",
        name: "Meta Model API",
        base_url: "https://api.meta.ai/v1",
        protocol: Protocol::Chat,
        key_env: Some("MODEL_API_KEY"),
        default_model: Some("muse-ember-1.1"),
        note: Some(
            "Models ending in -contributor let Meta train on your prompts, files and replies.",
        ),
    },
    ProviderInfo {
        id: "openai",
        name: "OpenAI",
        base_url: "https://api.openai.com/v1",
        protocol: Protocol::Responses,
        key_env: Some("OPENAI_API_KEY"),
        default_model: None,
        note: None,
    },
    ProviderInfo {
        id: "openrouter",
        name: "OpenRouter",
        base_url: "https://openrouter.ai/api/v1",
        protocol: Protocol::Chat,
        key_env: Some("OPENROUTER_API_KEY"),
        default_model: None,
        note: Some("One key for many vendors' models; ids look like vendor/model."),
    },
    ProviderInfo {
        id: "deepseek",
        name: "DeepSeek",
        base_url: "https://api.deepseek.com/v1",
        protocol: Protocol::Chat,
        key_env: Some("DEEPSEEK_API_KEY"),
        default_model: None,
        note: None,
    },
    ProviderInfo {
        id: "groq",
        name: "Groq",
        base_url: "https://api.groq.com/openai/v1",
        protocol: Protocol::Chat,
        key_env: Some("GROQ_API_KEY"),
        default_model: None,
        note: None,
    },
    ProviderInfo {
        id: "ollama",
        name: "Ollama (local)",
        base_url: "http://localhost:11434/v1",
        protocol: Protocol::Chat,
        key_env: None,
        default_model: None,
        note: Some("Runs on this machine; nothing is sent elsewhere. No key."),
    },
    // Not to be mixed up with Groq above, which hosts other makers' models.
    ProviderInfo {
        id: "xai",
        name: "xAI (Grok)",
        base_url: "https://api.x.ai/v1",
        protocol: Protocol::Chat,
        key_env: Some("XAI_API_KEY"),
        default_model: None,
        note: None,
    },
];

impl ProviderInfo {
    /// Where requests go. `FORGE_BASE_URL` overrides it, for a proxy or a test
    /// server; the key is sent wherever this says, so only the user's own
    /// environment may change it, never anything the model wrote.
    pub fn endpoint(&self, env: impl Fn(&str) -> Option<String>) -> String {
        env("FORGE_BASE_URL")
            .map(|url| url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| self.base_url.to_owned())
    }
}

pub fn find(id: &str) -> Option<&'static ProviderInfo> {
    CATALOG.iter().find(|p| p.id == id)
}

/// Ids become JSON keys and are typed by people, so keep them boring.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
