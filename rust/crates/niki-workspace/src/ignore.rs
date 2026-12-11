//! `.gitignore` rules and the walk that honours them.
//!
//! Supported, as git reads them: blank lines and `#` comments; glob lines with
//! `*`, `?`, `[...]` and `**`; a leading `/` or an inner `/` that anchors a
//! pattern to the directory of its `.gitignore`; a trailing `/` that matches
//! directories only; `!` negation, where the last matching rule wins; a leading
//! `\` that escapes `#` or `!`; a `.gitignore` in every directory, read as the
//! walk enters it; and `.git/info/exclude` at the root.
//!
//! As in git, a file inside an ignored directory cannot be re-included: the
//! directory is pruned before its contents are seen. Not supported: the global
//! `core.excludesFile` and trailing-space escapes.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use globset::{GlobBuilder, GlobMatcher};

/// Directory names a walk never enters, whatever `.gitignore` says.
pub const SKIPPED_DIRS: [&str; 5] = [".git", "node_modules", "target", ".venv", "__pycache__"];

/// One line of one ignore file.
#[derive(Debug)]
struct Rule {
    glob: GlobMatcher,
    negate: bool,
    directory_only: bool,
}

/// The rules of one ignore file, and the directory they are relative to.
#[derive(Debug)]
struct RuleFile {
    /// Root-relative directory holding the file; empty for the root.
    base: PathBuf,
    rules: Vec<Rule>,
}

impl RuleFile {
    fn parse(base: PathBuf, text: &str) -> Self {
        let rules = text.lines().filter_map(parse_line).collect();
        Self { base, rules }
    }

    fn load(base: PathBuf, file: &Path) -> Option<Arc<Self>> {
        let text = fs::read_to_string(file).ok()?;
        let parsed = Self::parse(base, &text);
        (!parsed.rules.is_empty()).then(|| Arc::new(parsed))
    }

    /// The verdict of the last rule matching `relative`, if any matches.
    fn verdict(&self, relative: &Path, is_dir: bool) -> Option<bool> {
        let local = relative.strip_prefix(&self.base).ok()?;
        self.rules
            .iter()
            .rev()
            .find(|rule| (!rule.directory_only || is_dir) && rule.glob.is_match(local))
            .map(|rule| !rule.negate)
    }
}

fn parse_line(line: &str) -> Option<Rule> {
    let line = line.trim_end_matches(['\r', ' ', '\t']);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (negate, line) = match line.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, line.strip_prefix('\\').unwrap_or(line)),
    };
    let (line, directory_only) = match line.strip_suffix('/') {
        Some(rest) => (rest, true),
        None => (line, false),
    };
    let anchored = line.contains('/');
    let pattern = line.trim_start_matches('/');
    if pattern.is_empty() {
        return None;
    }
    let expanded = if anchored || pattern.starts_with("**/") {
        pattern.to_owned()
    } else {
        format!("**/{pattern}")
    };
    let glob = GlobBuilder::new(&expanded)
        .literal_separator(true)
        .backslash_escape(true)
        .build()
        .ok()?
        .compile_matcher();
    Some(Rule {
        glob,
        negate,
        directory_only,
    })
}

/// The ignore files in force for one directory, outermost first.
#[derive(Debug, Clone, Default)]
struct Chain(Vec<Arc<RuleFile>>);

impl Chain {
    fn with(&self, file: Option<Arc<RuleFile>>) -> Self {
        match file {
            Some(file) => {
                let mut files = self.0.clone();
                files.push(file);
                Self(files)
            }
            None => self.clone(),
        }
    }

    /// Whether `relative` is ignored: the innermost file with an opinion wins,
    /// and within a file the last matching line.
    fn ignored(&self, relative: &Path, is_dir: bool) -> bool {
        self.0
            .iter()
            .rev()
            .find_map(|file| file.verdict(relative, is_dir))
            .unwrap_or(false)
    }
}

/// A walk over a workspace that honours `.gitignore`.
#[derive(Debug, Clone)]
pub struct Walker {
    root: PathBuf,
    skipped: Vec<String>,
}

/// A root-relative file path with forward separators, on every platform.
///
/// The index is matched and displayed with `/` patterns and headings, so a
/// Windows separator must not leak into stored paths. Only the pushed file
/// paths are converted; the walk itself keeps native joins.
fn normalize_relative(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        PathBuf::from(path.display().to_string().replace('\\', "/"))
    }
    #[cfg(not(windows))]
    {
        path
    }
}

impl Walker {
    /// A walker for `root`, skipping [`SKIPPED_DIRS`].
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            skipped: SKIPPED_DIRS.iter().map(|name| (*name).to_owned()).collect(),
        }
    }

    /// Skip directories with these names too.
    #[must_use]
    pub fn skip_dirs(mut self, names: &[&str]) -> Self {
        self.skipped
            .extend(names.iter().map(|name| (*name).to_owned()));
        self
    }

    /// Whether a root-relative path would be left out of a walk from the root.
    #[must_use]
    pub fn is_ignored(&self, relative: &Path, is_dir: bool) -> bool {
        let mut chain = self.root_chain();
        let mut directory = PathBuf::new();
        let parents: Vec<&OsStr> = relative
            .parent()
            .map(|parent| parent.iter().collect())
            .unwrap_or_default();
        for part in parents {
            directory.push(part);
            if self.skips_name(part) || chain.ignored(&directory, true) {
                return true;
            }
            chain = chain.with(self.load(&directory));
        }
        let name_skipped = is_dir
            && relative
                .file_name()
                .is_some_and(|name| self.skips_name(name));
        let git_marker = relative.file_name() == Some(OsStr::new(".git"));
        name_skipped || git_marker || chain.ignored(relative, is_dir)
    }

    /// Every regular file below `start`, as root-relative paths, sorted.
    ///
    /// `start` is a directory inside the root, relative or absolute. It is
    /// searched even when it is itself ignored, the way a person who names an
    /// ignored directory expects; what lies below it still follows the rules.
    /// Symlinks are not followed, and an unreadable subdirectory is pruned.
    ///
    /// # Errors
    ///
    /// Fails when `start` cannot be read.
    pub fn files(&self, start: &Path) -> io::Result<Vec<PathBuf>> {
        let start = start
            .strip_prefix(&self.root)
            .unwrap_or(start)
            .to_path_buf();
        let mut chain = self.root_chain();
        let mut directory = PathBuf::new();
        for part in &start {
            directory.push(part);
            chain = chain.with(self.load(&directory));
        }
        fs::read_dir(self.root.join(&start))?;

        let mut files = Vec::new();
        let mut pending = vec![(start, chain)];
        while let Some((directory, chain)) = pending.pop() {
            let Ok(entries) = fs::read_dir(self.root.join(&directory)) else {
                continue;
            };
            for entry in entries.flatten() {
                let Ok(file_type) = entry.file_type() else {
                    continue;
                };
                if file_type.is_symlink() {
                    continue;
                }
                let name = entry.file_name();
                let relative = directory.join(&name);
                if file_type.is_dir() {
                    if self.skips_name(&name) || chain.ignored(&relative, true) {
                        continue;
                    }
                    let inner = chain.with(self.load(&relative));
                    pending.push((relative, inner));
                } else if file_type.is_file() {
                    // A `.git` file marks a worktree, where `.git` is not a directory.
                    if name == ".git" || chain.ignored(&relative, false) {
                        continue;
                    }
                    files.push(normalize_relative(relative));
                }
            }
        }
        files.sort();
        Ok(files)
    }

    fn skips_name(&self, name: &OsStr) -> bool {
        name.to_str()
            .is_some_and(|name| self.skipped.iter().any(|skipped| skipped == name))
    }

    fn root_chain(&self) -> Chain {
        let exclude = RuleFile::load(PathBuf::new(), &self.root.join(".git/info/exclude"));
        Chain::default().with(exclude).with(RuleFile::load(
            PathBuf::new(),
            &self.root.join(".gitignore"),
        ))
    }

    fn load(&self, directory: &Path) -> Option<Arc<RuleFile>> {
        RuleFile::load(
            directory.to_path_buf(),
            &self.root.join(directory).join(".gitignore"),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, relative: &str, text: &str) {
        let path = root.join(relative);
        fs::create_dir_all(path.parent().expect("parent")).expect("dirs");
        fs::write(path, text).expect("write");
    }

    fn walk(root: &Path) -> Vec<String> {
        Walker::new(root)
            .files(Path::new(""))
            .expect("walks")
            .iter()
            .map(|path| path.to_string_lossy().replace('\\', "/"))
            .collect()
    }

    #[test]
    fn negation_re_includes_a_file_and_the_last_rule_wins() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, ".gitignore", "*.log\n!keep.log\n");
        write(root, "a.log", "");
        write(root, "keep.log", "");
        write(root, "src/b.log", "");
        write(root, "src/main.rs", "");
        assert_eq!(walk(root), [".gitignore", "keep.log", "src/main.rs"]);
    }

    #[test]
    fn a_nested_gitignore_applies_below_its_directory_only() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, "web/.gitignore", "/generated/\n*.tmp\n");
        write(root, "web/generated/x.js", "");
        write(root, "web/src/y.tmp", "");
        write(root, "web/src/y.ts", "");
        write(root, "generated/z.js", "");
        write(root, "top.tmp", "");
        assert_eq!(
            walk(root),
            [
                "generated/z.js",
                "top.tmp",
                "web/.gitignore",
                "web/src/y.ts"
            ]
        );
    }

    #[test]
    fn anchors_directory_rules_and_escapes_follow_git() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(
            root,
            ".gitignore",
            "/only-root.txt\nbuild/\ndocs/*.html\n\\#hash\n# a comment\n",
        );
        write(root, "only-root.txt", "");
        write(root, "sub/only-root.txt", "");
        write(root, "build/out.o", "");
        write(root, "sub/build", "a file named build is not a directory");
        write(root, "docs/a.html", "");
        write(root, "docs/deep/b.html", "");
        write(root, "#hash", "");
        assert_eq!(
            walk(root),
            [
                ".gitignore",
                "docs/deep/b.html",
                "sub/build",
                "sub/only-root.txt"
            ]
        );
    }

    #[test]
    fn built_in_directories_and_git_exclude_are_skipped() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, ".git/info/exclude", "secret.txt\n");
        write(root, ".git/HEAD", "");
        write(root, "node_modules/x/index.js", "");
        write(root, "target/debug/app", "");
        write(root, "secret.txt", "");
        write(root, "ok.txt", "");
        assert_eq!(walk(root), ["ok.txt"]);
    }

    #[test]
    fn a_named_start_is_searched_even_when_ignored() {
        let dir = tempfile::tempdir().expect("dir");
        let root = dir.path();
        write(root, ".gitignore", "vendor/\n*.bak\n");
        write(root, "vendor/lib.rs", "");
        write(root, "vendor/old.bak", "");
        let files = Walker::new(root).files(Path::new("vendor")).expect("walks");
        assert_eq!(files, [PathBuf::from("vendor/lib.rs")]);
        let walker = Walker::new(root);
        assert!(walker.is_ignored(Path::new("vendor/lib.rs"), false));
        assert!(walker.is_ignored(Path::new("a.bak"), false));
        assert!(!walker.is_ignored(Path::new("src/a.rs"), false));
    }
}
