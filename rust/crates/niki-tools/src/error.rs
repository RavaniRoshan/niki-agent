use std::io;

use thiserror::Error;

/// A tool failure the model or the caller can act on.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error("{0}")]
    InvalidArguments(String),

    #[error("path escapes the workspace root {root}: {path}")]
    OutsideRoot { root: String, path: String },

    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },

    #[error("`old` does not occur in {path}{hint}")]
    NoMatch {
        path: String,
        /// Where the closest text is, or empty; starts with a separator.
        hint: String,
    },

    #[error(
        "`old` occurs {count} times in {path}{lines}; add surrounding lines to make it unique, \
         or pass replace_all to replace every occurrence"
    )]
    AmbiguousMatch {
        path: String,
        count: usize,
        /// Where the matches start, or empty; starts with a separator.
        lines: String,
    },

    #[error("invalid regular expression `{pattern}`: {message}")]
    Regex { pattern: String, message: String },

    #[error("invalid glob pattern `{pattern}`: {message}")]
    Glob { pattern: String, message: String },

    #[error("`{command}` timed out after {timeout:?}")]
    Timeout {
        command: String,
        timeout: std::time::Duration,
    },

    /// The question tool could not get a usable answer from the installed
    /// asker.
    #[error("{0}")]
    Ask(String),

    /// A tool backed by an external service — an MCP server — failed, or the
    /// server reported the tool's own `isError` result.
    #[error("{0}")]
    Mcp(String),

    /// A request to the network failed or answered with an error status.
    #[error("{0}")]
    Network(String),

    /// A delegated child agent could not be built or did not finish.
    #[error("subagent failed: {0}")]
    Subagent(String),

    /// A shell command could not be placed inside the requested boundary.
    #[error("execution boundary: {0}")]
    Sandbox(String),
}
