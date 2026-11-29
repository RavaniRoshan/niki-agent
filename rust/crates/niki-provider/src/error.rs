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
            body: body.chars().take(400).collect(),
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
