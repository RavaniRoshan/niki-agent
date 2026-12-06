//! Provider failures, each naming what the user can act on.

use thiserror::Error;

/// A request to a model provider failed.
#[derive(Debug, Error)]
pub enum ProviderError {
    /// The provider answered with a non-success status that retrying will not
    /// fix.
    #[error("{provider} returned HTTP {status}: {body}")]
    Http {
        /// Provider name, so a multi-provider session says which one failed.
        provider: String,
        /// Status code.
        status: u16,
        /// Response body, trimmed by the caller to a useful prefix.
        body: String,
    },
    /// The connection failed, or the response was cut short.
    #[error("{provider} could not be reached: {detail}")]
    Transport {
        /// Provider name.
        provider: String,
        /// Underlying message.
        detail: String,
    },
    /// The stream carried bytes this adapter does not understand.
    #[error("{provider} sent a stream this client cannot read: {detail}")]
    Decode {
        /// Provider name.
        provider: String,
        /// What was wrong.
        detail: String,
    },
    /// The provider block names a key variable that is unset or empty.
    #[error("{provider} needs an API key: set {var}")]
    MissingKey {
        /// Provider name.
        provider: String,
        /// Environment variable the provider block names.
        var: String,
    },
    /// The model answered that it cannot read images.
    ///
    /// A 400 that mentions images is this and not a generic failure: the
    /// request was well-formed, and the fix is on the person's side.
    #[error(
        "{provider} model {model} does not accept image input; remove the attachment or switch models"
    )]
    ImagesRejected {
        /// Provider name.
        provider: String,
        /// Model identifier the request named.
        model: String,
    },
    /// The server ended a stream it had started with an error of its own,
    /// such as Groq refusing a tool call the model wrote that does not match
    /// the tool's schema.
    #[error("{provider} ended the stream with an error: {message}")]
    Stream {
        /// Provider name.
        provider: String,
        /// The server's message.
        message: String,
        /// Whether sending the same request again can succeed: true for a
        /// refused tool call, which the model may write correctly next time,
        /// and for a transient status.
        retryable: bool,
    },
}

impl ProviderError {
    /// The error a non-success response becomes.
    ///
    /// A body that names images beside a refusal is [`Self::ImagesRejected`],
    /// so the person reads what to do instead of the vendor's JSON. Every other
    /// status keeps [`Self::Http`], which names the provider and the status.
    #[must_use]
    pub fn for_response(provider: &str, model: &str, status: u16, body: &str) -> Self {
        if mentions_images(body) {
            return Self::ImagesRejected {
                provider: provider.to_owned(),
                model: model.to_owned(),
            };
        }
        Self::Http {
            provider: provider.to_owned(),
            status,
            body: error_message(body).chars().take(400).collect(),
        }
    }

    /// Whether the failure is worth another attempt.
    ///
    /// Retrying only helps when nothing was accepted: a 408, 409, 425, 429 or a
    /// transient 5xx before the stream started. Everything else is the user's
    /// configuration or the provider's permanent answer. See
    /// [`crate::retry::is_retryable`] for the policy the clients use.
    #[must_use]
    pub fn is_retryable_status(status: u16) -> bool {
        crate::retry::is_retryable_status(status)
    }

    /// Whether the provider refused the request because it is too large for
    /// the model's context (or for the account's per-request token budget).
    ///
    /// Vendors word this differently and none shares a code, so the body is
    /// read for the phrases they use. Shrinking the conversation is the fix in
    /// every case, which is what the turn loop does with this answer.
    #[must_use]
    pub fn is_context_overflow(&self) -> bool {
        match self {
            Self::Http { status, body, .. } => {
                matches!(status, 400 | 413 | 422) && mentions_context_limit(body)
            }
            Self::Decode { detail, .. } => mentions_context_limit(detail),
            Self::Stream { message, .. } => mentions_context_limit(message),
            _ => false,
        }
    }

    /// The context window a too-long refusal states, in tokens.
    ///
    /// Vendors put the number in different sentences: `maximum context length
    /// is 128000 tokens`, `prompt is too long: 210000 tokens > 200000
    /// maximum`, `198000 + 8192 > 200000`, `exceeds the context window of
    /// 272000 tokens`. The window is the number a limit phrase names, or the
    /// right side of the last `>`. Anything below 1,024 is not a window, and a
    /// failure that is not a context overflow states none.
    #[must_use]
    pub fn stated_context_limit(&self) -> Option<u32> {
        if !self.is_context_overflow() {
            return None;
        }
        let text = match self {
            Self::Http { body, .. } => body.as_str(),
            Self::Decode { detail, .. } => detail.as_str(),
            Self::Stream { message, .. } => message.as_str(),
            _ => return None,
        };
        stated_limit(text)
    }
}

/// Phrases a vendor puts right before the window it enforces.
const LIMIT_PHRASES: [&str; 10] = [
    "maximum context length is",
    "context length is",
    "context length of",
    "context window of",
    "context window is",
    "context limit of",
    "context limit is",
    "maximum of",
    "limit of",
    "limit is",
];

/// The smallest number that can be a context window.
const MIN_WINDOW: u32 = 1_024;

/// The window `text` states; see [`ProviderError::stated_context_limit`].
fn stated_limit(text: &str) -> Option<u32> {
    let text = without_digit_commas(&text.to_ascii_lowercase());
    for phrase in LIMIT_PHRASES {
        if let Some(at) = text.find(phrase) {
            let rest = &text[at + phrase.len()..];
            if let Some(number) = leading_number(rest.trim_start())
                && number >= MIN_WINDOW
            {
                return Some(number);
            }
        }
    }
    let at = text.rfind('>')?;
    leading_number(text[at + 1..].trim_start()).filter(|number| *number >= MIN_WINDOW)
}

/// `text` with the commas inside numbers (`128,000`) removed.
fn without_digit_commas(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    for (index, character) in characters.iter().enumerate() {
        let between_digits = *character == ','
            && index > 0
            && characters[index - 1].is_ascii_digit()
            && characters.get(index + 1).is_some_and(char::is_ascii_digit);
        if !between_digits {
            out.push(*character);
        }
    }
    out
}

/// The integer `text` starts with, if it starts with one.
fn leading_number(text: &str) -> Option<u32> {
    let digits: String = text.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The sentence a JSON error body carries, or the body as it came.
///
/// OpenAI-compatible servers answer `{"error": {"message": "..."}}` and some
/// put a bare string in `error`; NVIDIA answers with an RFC 9457 problem
/// (`{"title": "Gone", "detail": "The model ... has reached its end of
/// life ..."}`). Showing that sentence instead of the JSON keeps the part a
/// person acts on, such as when a rate limit resets or that a model is gone.
fn error_message(body: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return body.to_owned();
    };
    let error = value.get("error").unwrap_or(&value);
    ["message", "detail", "title"]
        .iter()
        .find_map(|key| error.get(*key).and_then(serde_json::Value::as_str))
        .or_else(|| error.as_str())
        .map_or_else(|| body.to_owned(), str::to_owned)
}

/// Whether an error text says the prompt does not fit.
fn mentions_context_limit(text: &str) -> bool {
    const PHRASES: [&str; 13] = [
        "context length",
        "context_length",
        "context window",
        "maximum context",
        "prompt is too long",
        "input is too long",
        "too many tokens",
        "too many input tokens",
        "reduce the length",
        "exceeds the context",
        "request too large",
        "tokens exceeds",
        "input length",
    ];
    let text = text.to_ascii_lowercase();
    PHRASES.iter().any(|phrase| text.contains(phrase))
}

/// Whether a response body refuses image input.
fn mentions_images(body: &str) -> bool {
    let body = body.to_ascii_lowercase();
    let names_media =
        body.contains("image") || body.contains("vision") || body.contains("multimodal");
    let refuses = body.contains("not support")
        || body.contains("unsupported")
        || body.contains("not accept")
        || body.contains("invalid content")
        || body.contains("no support");
    names_media && refuses
}

#[cfg(test)]
mod tests {
    use super::ProviderError;

    fn http(body: &str) -> ProviderError {
        ProviderError::Http {
            provider: "p".to_owned(),
            status: 400,
            body: body.to_owned(),
        }
    }

    #[test]
    fn the_window_a_refusal_states_is_read() {
        let cases = [
            (
                "This model's maximum context length is 128000 tokens. However, your \
                 messages resulted in 130512 tokens.",
                128_000,
            ),
            (
                "prompt is too long: 210417 tokens > 200000 maximum",
                200_000,
            ),
            (
                "input length and `max_tokens` exceed context limit: 198000 + 8192 > 200000",
                200_000,
            ),
            (
                "Your input exceeds the context window of 272,000 tokens",
                272_000,
            ),
            ("context length is 32768, prompt is 40000 tokens", 32_768),
        ];
        for (body, window) in cases {
            assert_eq!(http(body).stated_context_limit(), Some(window), "{body}");
        }
    }

    #[test]
    fn a_refusal_without_a_window_states_none() {
        assert_eq!(http("prompt is too long").stated_context_limit(), None);
        assert_eq!(
            http("too many tokens: limit is 12").stated_context_limit(),
            None,
            "a number below a plausible window is not one"
        );
    }

    #[test]
    fn a_failure_that_is_not_an_overflow_states_none() {
        assert_eq!(
            http("rate limit of 30000 per minute").stated_context_limit(),
            None
        );
    }
}
