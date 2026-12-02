//! Workspace root detection and the file index that grep and glob read.
//!
//! The root is the boundary every file tool respects (rule 7 of `RULES.md`).
//! Index entries are built by joining a directory entry name onto a directory
//! this crate already enumerated, so no entry can name a path outside the root,
//! and symlinks are not followed for the same reason.
//!
//! The index is built on the first request and reused until [`Root::refresh`].
//!
//! Ignore rules follow `.gitignore` as described in `src/ignore.rs`, including
//! negation and nested files; the same [`Walker`] backs the file tools.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use globset::GlobBuilder;
use regex::Regex;

mod ignore;

pub use ignore::{SKIPPED_DIRS, Walker};

/// Directories the file index leaves out beyond [`SKIPPED_DIRS`].
const INDEX_SKIPPED_DIRS: [&str; 2] = ["dist", "build"];

/// Walk up from `start` to the nearest directory holding `.git` or `.niki`.
///
/// A file path resolves from its parent directory. The returned path is
/// canonicalized when the filesystem allows it, so it compares equal to other
/// canonical paths. A `.git` file counts as a marker: that is how a git worktree
/// points at its real repository. A start path with no parent is searched as
/// itself and yields `None` unless it holds a marker.
#[must_use]
pub fn detect_root(start: impl AsRef<Path>) -> Option<PathBuf> {
    let start = start.as_ref();
    let start = if start.is_file() {
        start.parent()?
    } else {
        start
    };
    start
        .ancestors()
        .find(|directory| is_marker(directory))
        .map(|directory| fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf()))
}

fn is_marker(directory: &Path) -> bool {
    directory.join(".git").exists() || directory.join(".niki").is_dir()
}

/// A workspace root plus its lazily built file index.
#[derive(Debug)]
pub struct Root {
    root: PathBuf,
    walker: Walker,
    index: Mutex<Option<Arc<Vec<PathBuf>>>>,
}

impl Root {
    /// Detect the root that contains `start`.
    #[must_use]
    pub fn detect(start: impl AsRef<Path>) -> Option<Self> {
        detect_root(start).map(Self::at)
    }

    fn at(root: PathBuf) -> Self {
        let walker = Walker::new(&root).skip_dirs(&INDEX_SKIPPED_DIRS);
        Self {
            root,
            walker,
            index: Mutex::new(None),
        }
    }

    /// The root directory, as returned by [`detect_root`].
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.root
    }

    /// Indexed files, sorted and named relative to the root.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Io`] when the root cannot be read.
    pub fn files(&self) -> Result<Vec<PathBuf>, WorkspaceError> {
        Ok(self.snapshot()?.as_ref().clone())
    }

    /// Rescan the root and replace the index, returning the file count.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Io`] when the root cannot be read.
    pub fn refresh(&self) -> Result<usize, WorkspaceError> {
        let files = Arc::new(self.scan()?);
        let count = files.len();
        *self.lock() = Some(files);
        Ok(count)
    }

    /// Lines of indexed files matching `pattern`, at most `limit` of them.
    ///
    /// Files that are not UTF-8 text or cannot be read are skipped: one binary
    /// file should not fail a search. A limit of zero searches nothing.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Regex`] for an invalid pattern and
    /// [`WorkspaceError::Io`] when the root cannot be read.
    pub fn grep(&self, pattern: &str, limit: usize) -> Result<Vec<LineMatch>, WorkspaceError> {
        let regex = Regex::new(pattern)?;
        let files = self.snapshot()?;
        let mut matches = Vec::new();
        for relative in files.iter() {
            if matches.len() >= limit {
                break;
            }
            let Ok(bytes) = fs::read(self.root.join(relative)) else {
                continue;
            };
            let Ok(text) = String::from_utf8(bytes) else {
                continue;
            };
            for (number, line) in text.lines().enumerate() {
                if regex.is_match(line) {
                    matches.push(LineMatch {
                        path: relative.clone(),
                        line: number + 1,
                        text: line.to_owned(),
                    });
                    if matches.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(matches)
    }

    /// Indexed files matching `pattern`, at most `limit` of them.
    ///
    /// The pattern is matched against the root-relative path, and `*` does not
    /// cross a directory separator: `*.rs` matches only files at the root,
    /// `**/*.rs` matches at any depth. Results keep the index order.
    ///
    /// # Errors
    ///
    /// Returns [`WorkspaceError::Glob`] for an invalid pattern and
    /// [`WorkspaceError::Io`] when the root cannot be read.
    pub fn glob(&self, pattern: &str, limit: usize) -> Result<Vec<PathBuf>, WorkspaceError> {
        let matcher = GlobBuilder::new(pattern)
            .literal_separator(true)
            .build()?
            .compile_matcher();
        let files = self.snapshot()?;
        let found = files
            .iter()
            .filter(|relative| matcher.is_match(relative))
            .take(limit)
            .cloned()
            .collect();
        Ok(found)
    }

    fn snapshot(&self) -> Result<Arc<Vec<PathBuf>>, WorkspaceError> {
        {
            let index = self.lock();
            if let Some(files) = index.as_ref() {
                return Ok(Arc::clone(files));
            }
        }
        let scanned = Arc::new(self.scan()?);
        let mut index = self.lock();
        Ok(Arc::clone(index.get_or_insert(scanned)))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Option<Arc<Vec<PathBuf>>>> {
        // The guard is only ever held for one assignment or clone, so a
        // poisoned lock still holds a usable index.
        self.index.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn scan(&self) -> Result<Vec<PathBuf>, WorkspaceError> {
        self.walker
            .files(Path::new(""))
            .map_err(|source| WorkspaceError::Io {
                path: self.root.clone(),
                source,
            })
    }
}

/// One matching line of one indexed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LineMatch {
    /// Path relative to the workspace root.
    pub path: PathBuf,
    /// One-based line number.
    pub line: usize,
    /// The line without its terminator.
    pub text: String,
}

#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    #[error("cannot read {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid regular expression: {0}")]
    Regex(#[from] regex::Error),
    #[error("invalid glob pattern: {0}")]
    Glob(#[from] globset::Error),
}
