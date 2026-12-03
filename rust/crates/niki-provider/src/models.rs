//! What is known about a model from its name alone.
//!
//! The context window decides when the turn loop shrinks a conversation before
//! the provider refuses it. Vendors do not report it in the stream, so this is
//! a table of published figures keyed by name prefix. An unknown name answers
//! `None`, and the loop then relies on the provider's own refusal instead of
//! guessing. A configured value always wins over the table.
//!
//! A local server may run a model with a smaller window than the model
//! supports (Ollama's default context is a few thousand tokens), so a figure
//! here is an upper bound for local models, not a promise.

/// Published context windows, in tokens, matched by name prefix in order.
///
/// More specific prefixes come first: `gpt-4o` before `gpt-4`, `llama3.1`
/// before `llama3`.
const WINDOWS: &[(&str, u32)] = &[
    // Anthropic.
    ("claude-", 200_000),
    // OpenAI.
    ("gpt-5", 400_000),
    ("gpt-4.1", 1_047_576),
    ("gpt-4o", 128_000),
    ("gpt-4-turbo", 128_000),
    ("gpt-4", 8_192),
    ("gpt-3.5-turbo", 16_385),
    ("gpt-oss", 131_072),
    ("o1", 200_000),
    ("o3", 200_000),
    ("o4-mini", 200_000),
    ("codex-mini", 200_000),
    // Google.
    ("gemini-1.5-pro", 2_097_152),
    ("gemini", 1_048_576),
    ("gemma-3", 131_072),
    ("gemma2", 8_192),
    // xAI.
    ("grok-4", 256_000),
    ("grok-code", 256_000),
    ("grok-3", 131_072),
    // DeepSeek.
    ("deepseek-chat", 64_000),
    ("deepseek-reasoner", 64_000),
    ("deepseek-coder-v2", 128_000),
    ("deepseek-r1", 128_000),
    ("deepseek-v3", 128_000),
    // Meta Llama, as hosted and as Ollama tags.
    ("llama-4", 131_072),
    ("llama4", 131_072),
    ("llama-3.1", 131_072),
    ("llama-3.2", 131_072),
    ("llama-3.3", 131_072),
    ("llama3.1", 131_072),
    ("llama3.2", 131_072),
    ("llama3.3", 131_072),
    ("llama3-", 8_192),
    ("llama3", 8_192),
    // Qwen.
    ("qwen3-coder", 262_144),
    ("qwen3", 32_768),
    ("qwen2.5-coder", 32_768),
    ("qwen2.5", 32_768),
    ("qwq", 131_072),
    // Mistral.
    ("codestral", 256_000),
    ("devstral", 128_000),
    ("mistral-large", 128_000),
    ("mistral-medium", 128_000),
    ("mistral-small", 32_000),
    ("mistral-nemo", 128_000),
    // Moonshot.
    ("kimi-k2", 131_072),
];

/// The context window a model publishes, when its name is known.
///
/// The name is matched after dropping a routing prefix (`openai/gpt-4o`,
/// `meta-llama/llama-3.3-70b`) and an Ollama tag (`qwen2.5-coder:7b`), without
/// regard to case.
#[must_use]
pub fn context_window(model: &str) -> Option<u32> {
    let name = model.rsplit('/').next().unwrap_or(model);
    let name = name.split(':').next().unwrap_or(name).to_ascii_lowercase();
    WINDOWS
        .iter()
        .find(|(prefix, _)| name.starts_with(prefix))
        .map(|(_, window)| *window)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_names_resolve_through_prefixes_tags_and_routes() {
        assert_eq!(context_window("claude-sonnet-4-5"), Some(200_000));
        assert_eq!(context_window("gpt-4o-mini"), Some(128_000));
        assert_eq!(context_window("gpt-4"), Some(8_192));
        assert_eq!(context_window("openai/gpt-oss-120b"), Some(131_072));
        assert_eq!(
            context_window("meta-llama/Llama-3.3-70B-Instruct"),
            Some(131_072)
        );
        assert_eq!(context_window("llama-3.3-70b-versatile"), Some(131_072));
        assert_eq!(context_window("qwen2.5-coder:7b"), Some(32_768));
        assert_eq!(context_window("llama3:8b"), Some(8_192));
        assert_eq!(context_window("llama3.1:8b"), Some(131_072));
        assert_eq!(context_window("gemini-2.5-pro"), Some(1_048_576));
    }

    #[test]
    fn an_unknown_name_is_not_guessed() {
        assert_eq!(context_window("mock-model"), None);
        assert_eq!(context_window(""), None);
    }
}
