//! The file inspector: a path the transcript names, read once and shown with
//! line numbers beside the conversation.
//!
//! Everything that touches the disk happens in [`load`] and [`resolve`], when
//! the pane opens. Drawing reads only the [`FileView`] they returned.

use std::io::Read as _;
use std::path::{Path, PathBuf};

/// The most of one file the pane reads.
pub const FILE_BYTES: u64 = 2 * 1024 * 1024;

/// The most lines the pane keeps.
const MAX_LINES: usize = 50_000;

/// Columns a tab takes in the pane.
const TAB_WIDTH: usize = 4;

/// One file as the inspector shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileView {
    /// The path as the person reads it: relative to the workspace when inside.
    pub path: String,
    /// The 1-based line the reference named, when it named one.
    pub line: Option<usize>,
    /// The file's lines, tabs expanded.
    pub lines: Vec<String>,
    /// Why there are no lines, or what was left out, in one sentence.
    pub problem: Option<String>,
    /// The first line drawn, 0-based.
    pub scroll: usize,
    /// Whether the next draw should place `line` a third of the way down,
    /// which needs the pane's height and so waits for the draw.
    pub anchor_pending: bool,
    /// Digest of the bytes this read saw, so a refresh can tell an untouched
    /// file from one rewritten under the tab. Empty for a problem view.
    pub revision: String,
    /// Whether a check found different bytes than this read holds.
    pub stale: bool,
    /// `len:modified-nanos` of the file at read time, for cheap stale polls
    /// that stat instead of re-reading. Empty when the read found no file.
    pub stat_sig: String,
    /// The in-document search text, empty when no search is running.
    pub search: String,
    /// Whether search matches case.
    pub case_sensitive: bool,
    /// 0-based line indexes matching `search`.
    pub search_matches: Vec<usize>,
    /// Which match `line` currently points at, when a search jump landed.
    pub search_current: Option<usize>,
    /// Whether this view is the placeholder of a load still in flight.
    pub loading: bool,
}

impl FileView {
    fn problem(path: String, line: Option<usize>, problem: impl Into<String>) -> Self {
        Self {
            path,
            line,
            lines: Vec::new(),
            problem: Some(problem.into()),
            scroll: 0,
            anchor_pending: false,
            revision: String::new(),
            stale: false,
            stat_sig: String::new(),
            search: String::new(),
            case_sensitive: false,
            search_matches: Vec::new(),
            search_current: None,
            loading: false,
        }
    }

    /// Move the view by `delta` lines, keeping at least one line on screen.
    pub fn scroll_by(&mut self, delta: isize) {
        self.anchor_pending = false;
        let last = self.lines.len().saturating_sub(1);
        self.scroll = self.scroll.saturating_add_signed(delta).min(last);
    }

    /// Recompute the search matches for the current query.
    pub fn recompute_search(&mut self) {
        self.search_matches.clear();
        self.search_current = None;
        if self.search.is_empty() {
            return;
        }
        let needle = if self.case_sensitive {
            self.search.clone()
        } else {
            self.search.to_lowercase()
        };
        for (index, line) in self.lines.iter().enumerate() {
            let haystack = if self.case_sensitive {
                line.clone()
            } else {
                line.to_lowercase()
            };
            if haystack.contains(&needle) {
                self.search_matches.push(index);
            }
        }
        if let Some(&first) = self.search_matches.first() {
            self.search_current = Some(first);
        }
    }

    /// Set the search text, keeping the case choice, and jump to its first hit.
    pub fn set_search(&mut self, query: &str, case_sensitive: bool) {
        self.search = query.to_owned();
        self.case_sensitive = case_sensitive;
        self.recompute_search();
        self.jump_to_current_match();
    }

    /// Jump `line` (and the next settle) to the current match.
    fn jump_to_current_match(&mut self) {
        if let Some(index) = self.search_current {
            self.line = Some(index + 1);
            self.anchor_pending = true;
        }
    }

    /// Move to the next or previous search match, wrapping.
    pub fn cycle_search(&mut self, forward: bool) {
        if self.search_matches.is_empty() {
            return;
        }
        let current = self
            .search_current
            .and_then(|line| self.search_matches.iter().position(|hit| *hit == line))
            .unwrap_or(0);
        let next = if forward {
            (current + 1) % self.search_matches.len()
        } else if current == 0 {
            self.search_matches.len() - 1
        } else {
            current - 1
        };
        self.search_current = Some(self.search_matches[next]);
        self.jump_to_current_match();
    }

    /// Reload the file from `root`, keeping scroll, search and the named line.
    ///
    /// Returns whether the bytes changed. The reload goes through [`load`],
    /// so the same root check applies on every read: an atomic replacement, a
    /// symlink swap or a deletion is judged against the workspace now, not
    /// against the path that held the file when the tab opened.
    pub fn refresh(&mut self, root: &Path) -> bool {
        let fresh = load(root, &self.path, self.line);
        if fresh.revision == self.revision && fresh.problem == self.problem {
            self.stale = false;
            return false;
        }
        let scroll = self.scroll.min(fresh.lines.len().saturating_sub(1));
        let line = self.line;
        let search = self.search.clone();
        let case_sensitive = self.case_sensitive;
        *self = fresh;
        self.line = line;
        self.scroll = scroll;
        self.anchor_pending = false;
        self.search = search;
        self.case_sensitive = case_sensitive;
        self.recompute_search();
        self.stale = false;
        true
    }

    /// Mark the view stale when the bytes on disk no longer match its read.
    ///
    /// The check reads the file once, through [`load`]; the showing lines are
    /// left untouched so a background change never swaps text under a reader.
    pub fn check_stale(&mut self, root: &Path) {
        let fresh = load(root, &self.path, self.line);
        self.stale = fresh.revision != self.revision;
    }

    /// Cheap stale poll: stat the file instead of re-reading it.
    ///
    /// The run loop calls this a few times a second on the showing document
    /// only, so an external edit, deletion or symlink swap earns the stale
    /// line promptly without any disk read past the one `stat`. The showing
    /// lines stay untouched until an explicit refresh. Returns whether the
    /// signature moved.
    pub fn poll_stale(&mut self, root: &Path) -> bool {
        if self.stat_sig.is_empty() {
            return false;
        }
        let current = resolve(root, &self.path)
            .and_then(|path| std::fs::metadata(&path).ok())
            .map(|metadata| stat_signature(&metadata))
            .unwrap_or_else(|| "missing".to_owned());
        if current != self.stat_sig {
            self.stale = true;
            true
        } else {
            false
        }
    }

    /// Put the referenced line a third of the way down a pane `height` lines
    /// tall, once.
    pub fn settle(&mut self, height: usize) {
        if !self.anchor_pending {
            return;
        }
        self.anchor_pending = false;
        if let Some(line) = self.line {
            self.scroll = line.saturating_sub(1).saturating_sub(height / 3);
        }
    }
}

/// The workspace file `raw` names, canonicalised, when there is one.
///
/// A relative path is joined to `root`; an absolute one must already be under
/// it. A path that leaves the workspace, does not exist or is not a regular
/// file is `None`.
#[must_use]
pub fn resolve(root: &Path, raw: &str) -> Option<PathBuf> {
    let candidate = Path::new(raw);
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let canonical = joined.canonicalize().ok()?;
    let root = root.canonicalize().ok()?;
    (canonical.starts_with(&root) && canonical.is_file()).then_some(canonical)
}

/// Read the file `raw` names for the inspector.
///
/// A file outside the workspace, a missing file, a directory and a binary file
/// each become a [`FileView`] with a one-line `problem` and no lines. A file
/// larger than [`FILE_BYTES`] shows its beginning and says so.
#[must_use]
pub fn load(root: &Path, raw: &str, line: Option<usize>) -> FileView {
    let shown = display_path(root, raw);
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        root.join(raw)
    };
    let Ok(canonical) = candidate.canonicalize() else {
        return FileView::problem(shown, line, "no such file in the workspace");
    };
    let inside = root
        .canonicalize()
        .is_ok_and(|root| canonical.starts_with(root));
    if !inside {
        return FileView::problem(shown, line, "this file is outside the workspace");
    }
    if canonical.is_dir() {
        return FileView::problem(shown, line, "this is a directory");
    }
    let file = match std::fs::File::open(&canonical) {
        Ok(file) => file,
        Err(error) => return FileView::problem(shown, line, format!("cannot read: {error}")),
    };
    let metadata = file.metadata().ok();
    let size = metadata.as_ref().map_or(0, std::fs::Metadata::len);
    let stat_sig = metadata.as_ref().map(stat_signature).unwrap_or_default();
    let mut bytes = Vec::new();
    if let Err(error) = file.take(FILE_BYTES).read_to_end(&mut bytes) {
        return FileView::problem(shown, line, format!("cannot read: {error}"));
    }
    let revision = niki_session::digest(&bytes);
    if bytes[..bytes.len().min(8 * 1024)].contains(&0) {
        let mut view = FileView::problem(shown, line, "binary file; nothing to show");
        view.revision = revision;
        view.stat_sig = stat_sig;
        return view;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<String> = text.lines().map(expand_tabs).collect();
    let mut problem = None;
    if size > FILE_BYTES {
        problem = Some("showing the first 2 MiB of a larger file".to_owned());
    }
    if lines.len() > MAX_LINES {
        lines.truncate(MAX_LINES);
        problem = Some(format!("showing the first {MAX_LINES} lines"));
    }
    let line = line.filter(|line| *line >= 1);
    FileView {
        path: shown,
        line,
        lines,
        problem,
        scroll: 0,
        anchor_pending: line.is_some(),
        revision,
        stale: false,
        stat_sig,
        search: String::new(),
        case_sensitive: false,
        search_matches: Vec::new(),
        search_current: None,
        loading: false,
    }
}

/// The `len:modified-nanos` signature a stale poll compares.
fn stat_signature(metadata: &std::fs::Metadata) -> String {
    let nanos = metadata
        .modified()
        .ok()
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    format!("{}:{nanos}", metadata.len())
}

/// The placeholder a tab shows while its first read is still in flight.
///
/// It carries the display path the finished view will have, so the tab and
/// title are stable from the moment the open is asked for.
#[must_use]
pub fn loading_view(root: &Path, raw: &str, line: Option<usize>) -> FileView {
    let mut view = FileView::problem(display_path(root, raw), line, "loading\\u{2026}");
    view.loading = true;
    view
}

/// A file load running on its own thread.
///
/// Dropping the job abandons the answer; the thread finishes its bounded
/// read and its send fails. The generation names the newest request for a
/// path, so a superseded answer is dropped rather than painted over a
/// fresher read.
#[derive(Debug)]
pub struct Job {
    receiver: std::sync::mpsc::Receiver<FileView>,
    /// The request number this load answers.
    pub generation: u64,
}

impl Job {
    /// Apply the answer without blocking, when it has arrived.
    #[must_use]
    pub fn try_recv(&self) -> Option<FileView> {
        self.receiver.try_recv().ok()
    }
}

/// Start loading `raw` under `root` on a thread of its own.
#[must_use]
pub fn spawn(generation: u64, root: PathBuf, raw: String, line: Option<usize>) -> Job {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(load(&root, &raw, line));
    });
    Job {
        receiver,
        generation,
    }
}

/// `raw` relative to `root` when it lies inside it, else as given.
fn display_path(root: &Path, raw: &str) -> String {
    let path = Path::new(raw);
    if !path.is_absolute() {
        return raw.trim_start_matches("./").to_owned();
    }
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    path.strip_prefix(&root)
        .map(|relative| relative.display().to_string().replace('\\', "/"))
        .unwrap_or_else(|_| raw.to_owned())
}

fn expand_tabs(line: &str) -> String {
    if !line.contains('\t') {
        return line.to_owned();
    }
    let mut out = String::with_capacity(line.len() + TAB_WIDTH);
    let mut column = 0;
    for character in line.chars() {
        if character == '\t' {
            let pad = TAB_WIDTH - column % TAB_WIDTH;
            out.extend(std::iter::repeat_n(' ', pad));
            column += pad;
        } else {
            out.push(character);
            column += 1;
        }
    }
    out
}

/// Characters that end a path in running text.
fn is_delimiter(character: char) -> bool {
    character.is_whitespace()
        || matches!(
            character,
            '"' | '\''
                | '`'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '|'
                | '='
        )
}

/// The path reference under display column `column` of `text`, if any.
///
/// The token around the column is cut at whitespace, quotes, brackets and
/// similar delimiters, then read by [`parse_reference`].
#[must_use]
pub fn reference_at(text: &str, column: usize) -> Option<(String, Option<usize>)> {
    let mut cells: Vec<(usize, char)> = Vec::new();
    let mut at = 0;
    for character in text.chars() {
        cells.push((at, character));
        at += niki_render::display_width(character.encode_utf8(&mut [0; 4])).max(1);
    }
    let hit = cells.iter().rposition(|(start, _)| *start <= column)?;
    if is_delimiter(cells[hit].1) {
        return None;
    }
    let mut first = hit;
    while first > 0 && !is_delimiter(cells[first - 1].1) {
        first -= 1;
    }
    let mut last = hit;
    while last + 1 < cells.len() && !is_delimiter(cells[last + 1].1) {
        last += 1;
    }
    let token: String = cells[first..=last].iter().map(|(_, c)| *c).collect();
    parse_reference(&token)
}

/// Read `token` as `path`, `path:line`, `path:line:column` or `path#Lline`.
///
/// The path must look like one — it holds a `/` or a `.` followed by a
/// letter — so a bare word or a number is not a reference. A URL is not one.
#[must_use]
pub fn parse_reference(token: &str) -> Option<(String, Option<usize>)> {
    let token = token.trim_end_matches(['.', ',', ':', ';', '!', '?']);
    let token = token.strip_prefix("file://").unwrap_or(token);
    if token.contains("://") || token.is_empty() {
        return None;
    }
    let (path, line) = if let Some((path, anchor)) = token.split_once("#L") {
        let digits: String = anchor.chars().take_while(char::is_ascii_digit).collect();
        (path, digits.parse().ok())
    } else {
        split_line(token)
    };
    let looks_like_path = path.contains('/')
        || path.rsplit_once('.').is_some_and(|(stem, extension)| {
            !stem.is_empty()
                && extension
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic())
        });
    if !looks_like_path || path.chars().all(|c| c == '.' || c == '/') {
        return None;
    }
    Some((path.to_owned(), line))
}

/// `src/a.rs:12:5` → (`src/a.rs`, 12); `src/a.rs` → (`src/a.rs`, none).
fn split_line(token: &str) -> (&str, Option<usize>) {
    let mut parts = token.rsplitn(3, ':');
    let last = parts.next().unwrap_or_default();
    let middle = parts.next();
    let rest = parts.next();
    let number = |text: &str| -> Option<usize> {
        (!text.is_empty() && text.chars().all(|c| c.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    };
    match (rest, middle, number(last)) {
        (Some(path), Some(line), Some(_)) if number(line).is_some() => (path, number(line)),
        (_, Some(_), Some(line)) => {
            let end = token.len() - last.len() - 1;
            (&token[..end], Some(line))
        }
        _ => (token, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_name_a_path_and_maybe_a_line() {
        let read = |token: &str| parse_reference(token);
        assert_eq!(read("src/lib.rs"), Some(("src/lib.rs".to_owned(), None)));
        assert_eq!(
            read("src/lib.rs:42"),
            Some(("src/lib.rs".to_owned(), Some(42)))
        );
        assert_eq!(
            read("src/lib.rs:42:7"),
            Some(("src/lib.rs".to_owned(), Some(42)))
        );
        assert_eq!(
            read("src/lib.rs#L9"),
            Some(("src/lib.rs".to_owned(), Some(9)))
        );
        assert_eq!(read("Cargo.toml."), Some(("Cargo.toml".to_owned(), None)));
        assert_eq!(read("README.md:"), Some(("README.md".to_owned(), None)));
    }

    #[test]
    fn words_numbers_and_urls_are_not_references() {
        assert_eq!(parse_reference("hello"), None);
        assert_eq!(parse_reference("3.14"), None);
        assert_eq!(parse_reference("https://example.test/a.rs"), None);
        assert_eq!(parse_reference("..."), None);
        assert_eq!(parse_reference(""), None);
    }

    #[test]
    fn the_token_under_the_column_is_found() {
        let text = "  edited `src/app.rs:120` and docs/UI.md";
        let at = text.find("app.rs").expect("present");
        assert_eq!(
            reference_at(text, at),
            Some(("src/app.rs".to_owned(), Some(120)))
        );
        let at = text.find("UI.md").expect("present");
        assert_eq!(
            reference_at(text, at),
            Some(("docs/UI.md".to_owned(), None))
        );
        assert_eq!(reference_at(text, 0), None, "a space");
        assert_eq!(reference_at(text, text.find("and").expect("and")), None);
    }

    #[test]
    fn a_path_inside_tool_arguments_is_found() {
        let text = r#"read_file {"file_path":"src/main.rs","offset":10}"#;
        let at = text.find("main").expect("present");
        // The quotes around the value cut the token, so the key and the `:`
        // that joins it to the value stay out of it.
        assert_eq!(
            reference_at(text, at),
            Some(("src/main.rs".to_owned(), None))
        );
    }

    #[test]
    fn a_workspace_file_loads_with_its_line_and_others_say_why_not() {
        let root = tempfile::tempdir().expect("root");
        std::fs::create_dir(root.path().join("src")).expect("dir");
        std::fs::write(root.path().join("src/a.rs"), "one\n\ttwo\nthree\n").expect("file");
        std::fs::write(root.path().join("blob.bin"), [0u8, 1, 2]).expect("bin");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("x.txt"), "x").expect("x");

        let view = load(root.path(), "src/a.rs", Some(2));
        assert_eq!(view.lines, vec!["one", "    two", "three"]);
        assert_eq!(view.line, Some(2));
        assert!(view.problem.is_none());
        assert!(view.anchor_pending);

        let missing = load(root.path(), "src/none.rs", None);
        assert_eq!(
            missing.problem.as_deref(),
            Some("no such file in the workspace")
        );
        let binary = load(root.path(), "blob.bin", None);
        assert!(binary.problem.expect("binary").contains("binary"));
        let directory = load(root.path(), "src", None);
        assert_eq!(directory.problem.as_deref(), Some("this is a directory"));
        let away = outside.path().join("x.txt");
        let away = load(root.path(), away.to_str().expect("utf-8"), None);
        assert_eq!(
            away.problem.as_deref(),
            Some("this file is outside the workspace")
        );
        let escape = load(root.path(), "../x.txt", None);
        assert!(escape.problem.is_some());

        assert!(resolve(root.path(), "src/a.rs").is_some());
        assert!(resolve(root.path(), "src").is_none());
        assert!(resolve(root.path(), "src/none.rs").is_none());
    }

    #[test]
    fn the_view_settles_the_line_a_third_down_and_scrolls_within_the_file() {
        let root = tempfile::tempdir().expect("root");
        let text: String = (1..=100).map(|n| format!("line {n}\n")).collect();
        std::fs::write(root.path().join("long.txt"), text).expect("file");
        let mut view = load(root.path(), "long.txt", Some(50));
        view.settle(30);
        assert_eq!(view.scroll, 39);
        view.settle(10);
        assert_eq!(view.scroll, 39, "settling happens once");
        view.scroll_by(1_000);
        assert_eq!(view.scroll, 99);
        view.scroll_by(-1_000);
        assert_eq!(view.scroll, 0);
    }

    #[test]
    fn a_refresh_reloads_bytes_and_keeps_scroll_and_search() {
        let root = tempfile::tempdir().expect("root");
        let path = root.path().join("a.txt");
        std::fs::write(&path, "alpha\nbeta\nalpha again\n").expect("file");
        let mut view = load(root.path(), "a.txt", None);
        view.scroll = 1;
        view.set_search("alpha", false);
        assert_eq!(view.search_matches, vec![0, 2]);

        // An atomic replacement, the way editors save: new file, then rename.
        let replacement = root.path().join(".a.txt.tmp");
        std::fs::write(&replacement, "alpha\nbeta\ngamma\nalpha again\n").expect("tmp");
        std::fs::rename(&replacement, &path).expect("rename");

        view.check_stale(root.path());
        assert!(view.stale, "the read is behind the replacement");
        assert!(view.refresh(root.path()));
        assert!(!view.stale);
        assert_eq!(view.lines.len(), 4);
        assert_eq!(view.scroll, 1, "the reader stays where they were");
        assert_eq!(view.search_matches, vec![0, 3]);

        assert!(
            !view.refresh(root.path()),
            "an untouched file reads unchanged"
        );
    }

    #[test]
    fn search_cycles_matches_and_honours_case() {
        let root = tempfile::tempdir().expect("root");
        std::fs::write(root.path().join("a.txt"), "Alpha\nalpha\nALPHA\nbeta\n").expect("file");
        let mut view = load(root.path(), "a.txt", None);
        view.set_search("alpha", false);
        assert_eq!(view.search_matches, vec![0, 1, 2]);
        assert_eq!(view.search_current, Some(0));
        assert_eq!(view.line, Some(1));
        view.cycle_search(true);
        assert_eq!(view.search_current, Some(1));
        assert_eq!(view.line, Some(2));
        view.cycle_search(true);
        view.cycle_search(true);
        assert_eq!(view.search_current, Some(0), "cycling wraps");
        view.set_search("alpha", true);
        assert_eq!(view.search_matches, vec![1]);
    }

    #[test]
    fn a_stat_poll_marks_stale_without_reloading_the_lines() {
        let root = tempfile::tempdir().expect("root");
        let path = root.path().join("a.txt");
        std::fs::write(&path, "one\n").expect("file");
        let mut view = load(root.path(), "a.txt", None);
        assert!(!view.stale);
        assert!(!view.poll_stale(root.path()), "untouched bytes poll clean");

        std::fs::write(&path, "one\ntwo, longer now\n").expect("external edit");
        assert!(view.poll_stale(root.path()));
        assert!(view.stale);
        assert_eq!(view.lines, vec!["one"], "the showing lines never swap");

        assert!(view.refresh(root.path()));
        assert!(!view.stale);
        assert_eq!(view.lines.len(), 2);
        assert!(
            !view.poll_stale(root.path()),
            "the refreshed read polls clean"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_swap_out_of_the_root_is_refused_on_refresh() {
        let root = tempfile::tempdir().expect("root");
        let outside = tempfile::tempdir().expect("outside");
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, "secret\n").expect("secret");
        let path = root.path().join("link.txt");
        std::fs::write(&path, "inside\n").expect("inside");
        let mut view = load(root.path(), "link.txt", None);
        assert_eq!(view.lines, vec!["inside"]);

        std::fs::remove_file(&path).expect("remove");
        std::os::unix::fs::symlink(&secret, &path).expect("symlink");
        assert!(view.refresh(root.path()));
        assert_eq!(
            view.lines,
            Vec::<String>::new(),
            "the outside bytes never show"
        );
        assert!(
            view.problem
                .as_deref()
                .is_some_and(|why| why.contains("outside")),
            "{:?}",
            view.problem
        );
    }
}
