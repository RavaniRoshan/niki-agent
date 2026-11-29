//! The prompts submitted this session and the file they outlive it in.

use std::env;
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Prompt history: newest last, walked backwards from the composer.
///
/// The file holds one JSON string per line. A line that does not parse is
/// skipped, so a half-written file costs one entry rather than the rest.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct History {
    entries: Vec<String>,
    cursor: Option<usize>,
    draft: String,
    path: Option<PathBuf>,
}

/// The longest remainder the composer will suggest as ghost text.
const MAX_SUGGESTION: usize = 160;

impl History {
    /// Open the history at `path`, reading what earlier launches recorded.
    ///
    /// A missing file is an empty history; nothing is written until a prompt
    /// is recorded.
    #[must_use]
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            entries: load(&path),
            cursor: None,
            draft: String::new(),
            path: Some(path),
        }
    }

    /// The history at `$NIKI_HOME/history.jsonl`, or under `$HOME/.niki` when
    /// `NIKI_HOME` is unset.
    ///
    /// With neither variable set the history stays in memory, so a launch with
    /// no home directory still recalls what it was told.
    #[must_use]
    pub fn from_env() -> Self {
        match history_path(env::var_os("NIKI_HOME"), env::var_os("HOME")) {
            Some(path) => Self::open(path),
            None => Self::default(),
        }
    }

    /// The file this history is read from and appended to, when it has one.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The rest of the newest single-line prompt that begins with `draft`.
    ///
    /// `None` for an empty or multi-line draft, while the arrows are walking
    /// history, when no entry extends the draft, or when the remainder is
    /// longer than [`MAX_SUGGESTION`] characters.
    #[must_use]
    pub fn suffix_for(&self, draft: &str) -> Option<String> {
        if draft.is_empty() || draft.contains('\n') || self.is_browsing() {
            return None;
        }
        self.entries.iter().rev().find_map(|entry| {
            if entry.contains('\n') {
                return None;
            }
            let suffix = entry.strip_prefix(draft)?;
            if suffix.is_empty() || suffix.chars().count() > MAX_SUGGESTION {
                return None;
            }
            Some(suffix.to_owned())
        })
    }

    /// Every recorded prompt, newest last.
    #[must_use]
    pub fn entries(&self) -> &[String] {
        &self.entries
    }

    /// Whether the arrows are walking back through recorded prompts.
    #[must_use]
    pub fn is_browsing(&self) -> bool {
        self.cursor.is_some()
    }

    /// Record a prompt that was sent, and say whether it was kept.
    ///
    /// A blank prompt and a repeat of the newest entry are not kept. A file
    /// that cannot be written costs the stored copy only, not the session.
    pub fn record(&mut self, prompt: &str) -> bool {
        self.reset();
        if prompt.trim().is_empty() || self.entries.last().is_some_and(|last| last == prompt) {
            return false;
        }
        self.entries.push(prompt.to_owned());
        self.append(prompt);
        true
    }

    /// Step one prompt back. The first step keeps `current` for [`Self::newer`].
    pub fn older(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        match self.cursor {
            None => {
                self.draft = current.to_owned();
                self.cursor = Some(self.entries.len() - 1);
            }
            Some(0) => {}
            Some(index) => self.cursor = Some(index - 1),
        }
        self.cursor.map(|index| self.entries[index].clone())
    }

    /// Step one prompt forward, then back to the draft that was there first.
    pub fn newer(&mut self) -> Option<String> {
        match self.cursor {
            Some(index) if index + 1 < self.entries.len() => {
                self.cursor = Some(index + 1);
                Some(self.entries[index + 1].clone())
            }
            Some(_) => {
                self.cursor = None;
                Some(std::mem::take(&mut self.draft))
            }
            None => None,
        }
    }

    /// Forget the walk, so the next arrow starts from the newest prompt again.
    pub fn reset(&mut self) {
        self.cursor = None;
        self.draft.clear();
    }

    fn append(&self, prompt: &str) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() && fs::create_dir_all(parent).is_err() {
                return;
            }
        }
        let Ok(line) = serde_json::to_string(prompt) else {
            return;
        };
        let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
            return;
        };
        let _ = writeln!(file, "{line}");
    }
}

fn load(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| serde_json::from_str::<String>(line).ok())
        .collect()
}

fn history_path(niki_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    state_path("history.jsonl", niki_home, home)
}

/// Where one state file lives: `$NIKI_HOME`, or `$HOME/.niki` when that is
/// unset, or nowhere at all when neither variable names a directory.
pub(crate) fn state_path(
    file: &str,
    niki_home: Option<OsString>,
    home: Option<OsString>,
) -> Option<PathBuf> {
    let root = non_empty(niki_home)
        .map(PathBuf::from)
        .or_else(|| non_empty(home).map(|home| PathBuf::from(home).join(".niki")))?;
    Some(root.join(file))
}

fn non_empty(value: Option<OsString>) -> Option<OsString> {
    value.filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_suggestion_is_the_rest_of_the_newest_matching_prompt() {
        let mut history = History::default();
        let _ = history.record("say hello world");
        let _ = history.record("say hello again");
        assert_eq!(
            history.suffix_for("say hel").as_deref(),
            Some("lo again"),
            "newest first"
        );
        assert_eq!(
            history.suffix_for("say hello again"),
            None,
            "already complete"
        );
        assert_eq!(history.suffix_for(""), None);
    }

    #[test]
    fn a_match_must_begin_at_the_start_and_stay_on_one_line() {
        let mut history = History::default();
        let _ = history.record("first line\nsecond line");
        let _ = history.record("second line");
        assert_eq!(history.suffix_for("second").as_deref(), Some(" line"));
        assert_eq!(
            history.suffix_for("irst"),
            None,
            "a prefix, not a substring"
        );

        let mut multiline = History::default();
        let _ = multiline.record("long\nprompt");
        assert_eq!(multiline.suffix_for("long\n"), None);
    }

    #[test]
    fn a_very_long_remainder_is_skipped() {
        let mut history = History::default();
        let _ = history.record(&format!("why {}", "x".repeat(200)));
        assert_eq!(history.suffix_for("why"), None);
    }

    #[test]
    fn a_recalled_prompt_suggests_nothing() {
        let mut history = History::default();
        let _ = history.record("run the tests");
        let _ = history.older("");
        assert!(history.is_browsing());
        assert_eq!(history.suffix_for("run"), None);
    }

    #[test]
    fn unicode_drafts_never_split_a_character() {
        let mut history = History::default();
        let _ = history.record("fix the naïve parser");
        assert_eq!(
            history.suffix_for("fix the naï").as_deref(),
            Some("ve parser")
        );
    }

    #[test]
    fn the_home_variable_names_the_file_and_home_is_the_fallback() {
        assert_eq!(
            history_path(Some("/profile".into()), Some("/home/person".into())),
            Some(PathBuf::from("/profile/history.jsonl"))
        );
        assert_eq!(
            history_path(None, Some("/home/person".into())),
            Some(PathBuf::from("/home/person/.niki/history.jsonl"))
        );
        assert_eq!(history_path(None, None), None);
        assert_eq!(
            history_path(Some("".into()), Some("/home/person".into())),
            Some(PathBuf::from("/home/person/.niki/history.jsonl"))
        );
    }
}
