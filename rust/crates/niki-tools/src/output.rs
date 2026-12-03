use std::path::{Path, PathBuf};

use niki_provider::Image;

/// Hard cap on the text a tool returns to the model.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// Hard cap on the lines a tool returns to the model.
pub const MAX_OUTPUT_LINES: usize = 2_000;

/// What a command did, kept beside the text the model reads.
///
/// A tool that ran a process reports the process outcome here, separately from
/// the text and from whether dispatching the tool succeeded. A command that
/// exited nonzero ran fine; only its exit says it failed. A caller that paints
/// a test badge must read this, never the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandOutcome {
    /// The command line as it was handed to the shell.
    pub command: String,
    /// The directory the command ran in.
    pub cwd: PathBuf,
    /// The exit code, or `None` when the command ended on a signal.
    pub exit_code: Option<i32>,
    /// How long the command took.
    pub duration_ms: u64,
    /// Bytes of stdout kept before the cap.
    pub stdout_bytes: u64,
    /// Bytes of stderr kept before the cap.
    pub stderr_bytes: u64,
    /// Whether stdout was cut at the cap.
    pub stdout_truncated: bool,
    /// Whether stderr was cut at the cap.
    pub stderr_truncated: bool,
}

impl CommandOutcome {
    /// Whether the process exited zero.
    #[must_use]
    pub fn succeeded(&self) -> bool {
        self.exit_code == Some(0)
    }

    /// Whether the process ended on a signal rather than an exit code.
    #[must_use]
    pub fn signalled(&self) -> bool {
        self.exit_code.is_none()
    }
}

/// The longest before-image kept for a restore, in bytes.
pub const MAX_RESTORE_TEXT: usize = 256 * 1024;

/// One file a tool changed, with fingerprints taken at the write boundary.
///
/// The digests are what a later restore compares against: a person's edit after
/// the tool's leaves the digest different, and the restore refuses instead of
/// overwriting them. `before_text` is kept only for text within
/// [`MAX_RESTORE_TEXT`]; `restorable` says whether the before-image is complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMutation {
    /// Absolute path of the file as the tool resolved it.
    pub path: PathBuf,
    /// Digest before the change; `None` when the file did not exist.
    pub before_sha: Option<String>,
    /// Digest after the change; `None` when the change removed the file.
    pub after_sha: Option<String>,
    /// The before-image, when it is text the store can keep whole.
    pub before_text: Option<String>,
    /// Whether a restore can reproduce the before-state exactly.
    pub restorable: bool,
}

impl FileMutation {
    /// Fingerprint a write, given what the file held and what it now holds.
    #[must_use]
    pub fn new(path: &Path, before: Option<&[u8]>, after: Option<&[u8]>) -> Self {
        let before_text = before.and_then(|bytes| {
            if bytes.len() > MAX_RESTORE_TEXT {
                return None;
            }
            std::str::from_utf8(bytes).ok().map(str::to_owned)
        });
        Self {
            path: path.to_path_buf(),
            before_sha: before.map(digest),
            after_sha: after.map(digest),
            restorable: before.is_none() || before_text.is_some(),
            before_text,
        }
    }
}

/// Lowercase hex SHA-256 of arbitrary bytes.
fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(64);
    for byte in digest {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Text returned for one tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolOutput {
    /// Text the model reads.
    pub text: String,
    /// Whether the text was cut by a cap.
    pub truncated: bool,
    /// Images the model can see, for a tool that read one.
    pub images: Vec<Image>,
    /// The process outcome, for a tool that ran a command.
    pub execution: Option<CommandOutcome>,
    /// Files the tool changed, with fingerprints from either side of the write.
    pub mutations: Vec<FileMutation>,
}

impl ToolOutput {
    /// Build an output, applying the line and byte caps and appending a marker
    /// when anything was cut.
    #[must_use]
    pub fn new(text: impl Into<String>) -> Self {
        let (text, truncated) = cap(text.into());
        Self {
            text,
            truncated,
            images: Vec::new(),
            execution: None,
            mutations: Vec::new(),
        }
    }

    /// Attach the files a mutating tool changed.
    #[must_use]
    pub fn with_mutations(mut self, mutations: Vec<FileMutation>) -> Self {
        self.mutations = mutations;
        self
    }

    /// Build an output that carries images beside its summary line.
    #[must_use]
    pub fn with_images(text: impl Into<String>, images: Vec<Image>) -> Self {
        let mut output = Self::new(text);
        output.images = images;
        output
    }

    /// Attach the process outcome a command tool observed.
    #[must_use]
    pub fn with_execution(mut self, outcome: CommandOutcome) -> Self {
        self.execution = Some(outcome);
        self
    }
}

fn marker() -> String {
    format!("\n\n[output truncated: exceeded {MAX_OUTPUT_LINES} lines or {MAX_OUTPUT_BYTES} bytes]")
}

fn cap(text: String) -> (String, bool) {
    if text.len() <= MAX_OUTPUT_BYTES && text.lines().count() <= MAX_OUTPUT_LINES {
        return (text, false);
    }

    let marker = marker();
    let budget = MAX_OUTPUT_BYTES.saturating_sub(marker.len());
    let mut end = floor_char_boundary(&text, text.len().min(budget));

    let mut newlines = 0usize;
    for (index, byte) in text[..end].bytes().enumerate() {
        if byte == b'\n' {
            newlines += 1;
            if newlines == MAX_OUTPUT_LINES {
                end = index + 1;
                break;
            }
        }
    }

    if end >= text.len() {
        return (text, false);
    }

    let mut out = String::with_capacity(end + marker.len());
    out.push_str(&text[..end]);
    out.push_str(&marker);
    (out, true)
}

fn floor_char_boundary(text: &str, mut index: usize) -> usize {
    if index >= text.len() {
        return text.len();
    }
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}
