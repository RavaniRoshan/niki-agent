//! How often each command has been run, so the command list can put the ones
//! this person reaches for first.
//!
//! The file holds one JSON object, `{"/help": 4, "/diff": 1}`. A file that does
//! not parse is an empty history rather than a launch failure, and the map is
//! capped so it cannot grow without bound.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::history::state_path;

/// Names the file keeps; the least used is dropped when it is full.
const USAGE_ENTRIES: usize = 128;

/// Command usage counts, by the canonical name the registry gives them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CommandUsage {
    counts: BTreeMap<String, u32>,
    path: Option<PathBuf>,
}

impl CommandUsage {
    /// Open the counts at `path`, reading what earlier launches recorded.
    ///
    /// A missing file is an empty history; nothing is written until a command
    /// is recorded.
    #[must_use]
    pub fn open(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        Self {
            counts: load(&path),
            path: Some(path),
        }
    }

    /// The counts at `$NIKI_HOME/usage.json`, or under `$HOME/.niki` when
    /// `NIKI_HOME` is unset.
    ///
    /// With neither variable set the counts stay in memory, so a launch with no
    /// home directory still ranks today's commands.
    #[must_use]
    pub fn from_env() -> Self {
        match state_path("usage.json", env::var_os("NIKI_HOME"), env::var_os("HOME")) {
            Some(path) => Self::open(path),
            None => Self::default(),
        }
    }

    /// The file these counts are read from and written to, when they have one.
    #[must_use]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// How many times `name` has been run; zero when it never has.
    #[must_use]
    pub fn count(&self, name: &str) -> u32 {
        self.counts.get(name).copied().unwrap_or(0)
    }

    /// Count one run of `name` and write the file back.
    ///
    /// A file that cannot be written costs the stored copy only, not the
    /// session; the in-memory count still applies to this launch.
    pub fn record(&mut self, name: &str) {
        let count = self.counts.entry(name.to_owned()).or_insert(0);
        *count = count.saturating_add(1);
        while self.counts.len() > USAGE_ENTRIES {
            let Some(least) = self
                .counts
                .iter()
                .min_by_key(|(name, count)| (*count, name.as_str()))
                .map(|(name, _)| name.clone())
            else {
                break;
            };
            self.counts.remove(&least);
        }
        self.save();
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
            && fs::create_dir_all(parent).is_err()
        {
            return;
        }
        let Ok(text) = serde_json::to_string(&self.counts) else {
            return;
        };
        let _ = fs::write(path, text);
    }
}

fn load(path: &Path) -> BTreeMap<String, u32> {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_round_trip_through_the_file() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage.json");
        let mut usage = CommandUsage::open(&path);
        assert_eq!(usage.count("/help"), 0);

        usage.record("/help");
        usage.record("/help");
        usage.record("/diff");

        let again = CommandUsage::open(&path);
        assert_eq!(again.count("/help"), 2);
        assert_eq!(again.count("/diff"), 1);
        assert_eq!(again.count("/quit"), 0);
        assert_eq!(again.path(), Some(path.as_path()));
    }

    #[test]
    fn the_map_is_capped_and_drops_the_least_used() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut usage = CommandUsage::open(temp.path().join("usage.json"));
        usage.record("/kept");
        usage.record("/kept");
        for index in 0..(USAGE_ENTRIES + 5) {
            usage.record(&format!("/once-{index}"));
        }
        assert_eq!(usage.counts.len(), USAGE_ENTRIES);
        assert_eq!(usage.count("/kept"), 2, "the used one survives the cap");
        assert_eq!(usage.count("/once-0"), 0, "the oldest one-offs fall out");
    }

    #[test]
    fn a_corrupt_or_missing_file_starts_empty() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("usage.json");
        fs::write(&path, "{not json").expect("write");
        assert_eq!(CommandUsage::open(&path).count("/help"), 0);
        assert_eq!(
            CommandUsage::open(temp.path().join("absent.json")).count("/help"),
            0
        );
    }

    #[test]
    fn a_nameless_home_keeps_the_counts_in_memory() {
        assert_eq!(state_path("usage.json", None, None), None);
    }
}
