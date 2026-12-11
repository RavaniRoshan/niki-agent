//! What changed, who changed it, and where a review comment may point.
//!
//! The inspector answers three questions about a hunk: which file it is in,
//! which revision it describes, and whether the agent wrote it. Only the last
//! one needs a rule. The agent reports a [`FileMutation`] at its own write
//! boundary with the digests before and after the write; a file whose current
//! bytes still hash to the recorded after-state is exactly what the agent
//! left. A file with no record in this turn belongs to whoever was already
//! working in the tree, and a file that changed after the write is mixed
//! because neither side can be proven line by line.
//!
//! A comment anchor names the path, the hunk's line range and a fingerprint of
//! the hunk's own text. A later collection that finds the same fingerprint at
//! a different range can offer to move the comment; one that finds a different
//! fingerprint reports the comment stale instead of silently retargeting it.
//!
//! Collection runs on its own thread. [`Job`] owns the receiving end, so the
//! screen asks for a view, keeps drawing, and applies the answer when it
//! arrives; a newer request replaces the older one and the older answer is
//! dropped rather than painted.
//!
//! [`FileMutation`]: niki_tools::FileMutation

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

use niki_render::{DiffKind, DiffLine, DiffTheme, FileDiff, Hunk};
use sha2::{Digest as _, Sha256};

use crate::diff_source::{self, DiffSection, FileChange, SectionView};

/// The largest file text the inspector diffs; a bigger file is a note.
pub const MAX_FILE_BYTES: usize = 2 << 20;
/// Files one all-files view lists; the rest is reported withheld.
pub const MAX_ALL_FILES: usize = 500;
/// Files one change view lists.
pub const MAX_FILES: usize = 20;
/// Hunks one change view keeps; the rest is reported withheld.
pub const MAX_HUNKS: usize = 200;
/// Context lines kept around each change.
const CONTEXT: usize = 3;
/// Both sides together above this many lines use the whole-region fallback.
const MAX_DIFF_LINES: usize = 4_000;
/// The longest edit script Myers looks for before the fallback takes over.
const MAX_EDIT_DISTANCE: usize = 512;

/// Which change set the inspector shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// Files the running turn wrote, diffed from what they held before.
    ThisTurn,
    /// Everything the working tree has against the index and `HEAD`.
    WorkingTree,
    /// Every file git knows about, expanded one at a time.
    AllFiles,
}

impl Scope {
    /// The word the inspector heading uses.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ThisTurn => "changed this turn",
            Self::WorkingTree => "working tree",
            Self::AllFiles => "all files",
        }
    }

    /// The scope `f3` switches to next.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::ThisTurn => Self::WorkingTree,
            Self::WorkingTree => Self::AllFiles,
            Self::AllFiles => Self::ThisTurn,
        }
    }
}

/// Who a change is attributed to, as far as the evidence proves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Owner {
    /// The agent wrote the file and nothing has touched it since.
    Agent,
    /// The file has no record in this turn, so the agent did not write it.
    PreExisting,
    /// Both sides touched the file; neither can be separated line by line.
    Mixed,
    /// The file could not be observed, so no attribution is claimed.
    Unknown,
}

impl Owner {
    /// The word the inspector and an exported summary use.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Agent => "agent",
            Self::PreExisting => "pre-existing",
            Self::Mixed => "mixed",
            Self::Unknown => "unknown",
        }
    }
}

/// What the agent's write boundary recorded about one file.
///
/// The record is what makes attribution a measurement rather than a guess:
/// [`Owner::Agent`] needs the current bytes to hash to [`after_sha`]
/// (Self::after_sha), and the before-image is what the turn's own diff is
/// computed from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditRecord {
    /// Absolute path the tool resolved.
    pub path: PathBuf,
    /// Digest before the write; `None` when the file did not exist.
    pub before_sha: Option<String>,
    /// Digest after the write; `None` when the write removed the file.
    pub after_sha: Option<String>,
    /// The before-image, when the tool could keep it whole.
    pub before_text: Option<String>,
}

impl EditRecord {
    /// Whether the bytes on disk are still exactly what the write left.
    #[must_use]
    pub fn holds(&self, current: Option<&[u8]>) -> bool {
        match (&self.after_sha, current) {
            (None, None) => true,
            (Some(after), Some(bytes)) => *after == digest(bytes),
            _ => false,
        }
    }
}

/// The owner a record and the current bytes prove.
#[must_use]
pub fn owner(record: Option<&EditRecord>, current: Option<&[u8]>) -> Owner {
    match record {
        None => Owner::PreExisting,
        Some(record) if record.holds(current) => Owner::Agent,
        Some(_) => Owner::Mixed,
    }
}

/// A review comment's place in a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anchor {
    /// Path relative to the session root, `/`-separated.
    pub path: String,
    /// Digest of the hunk's path and text; a moved hunk keeps it.
    pub fingerprint: String,
    /// The old file's first line in the hunk.
    pub old_start: u32,
    /// The new file's first line in the hunk.
    pub new_start: u32,
    /// The last new-side line the hunk covers.
    pub new_end: u32,
}

impl Anchor {
    /// The anchor for one hunk of one file.
    #[must_use]
    pub fn of(path: &str, hunk: &Hunk) -> Self {
        let new_end = hunk
            .lines
            .iter()
            .filter_map(|line| line.new_no)
            .max()
            .unwrap_or(hunk.new_start);
        Self {
            path: path.to_owned(),
            fingerprint: hunk_fingerprint(path, hunk),
            old_start: hunk.old_start,
            new_start: hunk.new_start,
            new_end,
        }
    }

    /// Whether `other` is the same hunk, wherever it now sits.
    ///
    /// A match with different numbers is a hunk that moved: the caller may
    /// offer the new place, but must not move the comment on its own.
    #[must_use]
    pub fn same_hunk(&self, other: &Self) -> bool {
        self.path == other.path && self.fingerprint == other.fingerprint
    }

    /// The range in the words a person reads, e.g. `src/app.rs:120-126`.
    #[must_use]
    pub fn range_label(&self) -> String {
        if self.new_end > self.new_start {
            format!("{}:{}-{}", self.path, self.new_start, self.new_end)
        } else {
            format!("{}:{}", self.path, self.new_start)
        }
    }
}

/// One hunk and who the evidence attributes it to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeHunk {
    /// The unified hunk.
    pub hunk: Hunk,
    /// The owner of this hunk's changed lines.
    pub owner: Owner,
}

/// One changed file, ready for the inspector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeEntry {
    /// Path relative to the session root.
    pub path: String,
    /// Who the evidence attributes the file to.
    pub owner: Owner,
    /// Why the file has no hunks, when it has none.
    pub note: Option<String>,
    /// The hunks, in file order.
    pub hunks: Vec<ChangeHunk>,
    /// Digest of the file content the view was computed from.
    pub fingerprint: String,
    /// Lines the view shows as added.
    pub additions: usize,
    /// Lines the view shows as removed.
    pub deletions: usize,
}

impl ChangeEntry {
    /// The anchor for one of this entry's hunks.
    #[must_use]
    pub fn anchor(&self, hunk: usize) -> Option<Anchor> {
        self.hunks
            .get(hunk)
            .map(|change| Anchor::of(&self.path, &change.hunk))
    }
}

/// Every change one scope shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeSet {
    /// Which scope produced it.
    pub scope: Scope,
    /// The files, in path order.
    pub entries: Vec<ChangeEntry>,
    /// What the caps left out, when they left out anything.
    pub withheld: Option<String>,
}

impl ChangeSet {
    /// A digest of every path and fingerprint, so a pinned view can tell
    /// whether the tree it describes is still the one on disk.
    #[must_use]
    pub fn revision(&self) -> String {
        let mut hasher = Sha256::new();
        for entry in &self.entries {
            hasher.update(entry.path.as_bytes());
            hasher.update(b"\0");
            hasher.update(entry.fingerprint.as_bytes());
            hasher.update(b"\n");
        }
        hex(&hasher.finalize())
    }

    /// How many hunks the view holds.
    #[must_use]
    pub fn hunk_count(&self) -> usize {
        self.entries.iter().map(|entry| entry.hunks.len()).sum()
    }

    /// The entry for `path`, if the view has one.
    #[must_use]
    pub fn entry(&self, path: &str) -> Option<&ChangeEntry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// The hunk an anchor names in this view, wherever it now sits.
    #[must_use]
    pub fn hunk_at(&self, anchor: &Anchor) -> Option<(&ChangeEntry, &ChangeHunk)> {
        let entry = self.entry(&anchor.path)?;
        entry
            .hunks
            .iter()
            .find(|change| anchor.same_hunk(&Anchor::of(&anchor.path, &change.hunk)))
            .map(|change| (entry, change))
    }
}

/// Collect the files the running turn wrote, diffed against their before-image.
///
/// This is the only scope that proves authorship: each file is compared to the
/// digest its own write recorded, so a file that still matches is exactly what
/// the agent left.
#[must_use]
pub fn this_turn(root: &Path, edits: &[EditRecord]) -> ChangeSet {
    let mut latest: BTreeMap<String, &EditRecord> = BTreeMap::new();
    for edit in edits {
        latest.insert(relative_path(root, &edit.path), edit);
    }
    let mut entries = Vec::new();
    let mut withheld = 0usize;
    for (relative, record) in latest {
        if entries.len() >= MAX_FILES {
            withheld += 1;
            continue;
        }
        entries.push(turn_entry(&relative, record));
    }
    ChangeSet {
        scope: Scope::ThisTurn,
        entries,
        withheld: withheld_line(withheld, "file"),
    }
}

fn turn_entry(relative: &str, record: &EditRecord) -> ChangeEntry {
    let current = match std::fs::read(record.path.as_path()) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return ChangeEntry {
                path: relative.to_owned(),
                owner: Owner::Unknown,
                note: Some(format!("could not read: {error}")),
                hunks: Vec::new(),
                fingerprint: String::new(),
                additions: 0,
                deletions: 0,
            };
        }
    };
    let owner = owner(Some(record), current.as_deref());
    let before = record.before_text.as_deref();
    if current.is_none() {
        let deletions = before.map_or(0, |text| text.lines().count());
        return ChangeEntry {
            path: relative.to_owned(),
            owner,
            note: Some("deleted".to_owned()),
            hunks: Vec::new(),
            fingerprint: String::new(),
            additions: 0,
            deletions,
        };
    }
    let bytes = current.as_deref().unwrap_or_default();
    let fingerprint = digest(bytes);
    let Some(after) = std::str::from_utf8(bytes).ok() else {
        return ChangeEntry {
            path: relative.to_owned(),
            owner,
            note: Some("binary file; no textual diff".to_owned()),
            hunks: Vec::new(),
            fingerprint,
            additions: 0,
            deletions: 0,
        };
    };
    if bytes.len() > MAX_FILE_BYTES {
        return ChangeEntry {
            path: relative.to_owned(),
            owner,
            note: Some(format!("{} bytes is too large to diff", bytes.len())),
            hunks: Vec::new(),
            fingerprint,
            additions: 0,
            deletions: 0,
        };
    }
    let diff = text_diff(relative, before, after);
    let (hunks, withheld) = cap_hunks(
        diff.hunks
            .into_iter()
            .map(|hunk| ChangeHunk { hunk, owner })
            .collect(),
    );
    let (additions, deletions) = counts(&hunks);
    ChangeEntry {
        path: relative.to_owned(),
        owner,
        note: withheld.and_then(|count| withheld_line(count, "hunk")),
        hunks,
        fingerprint,
        additions,
        deletions,
    }
}

/// Label working-tree files with what the turn records can prove.
///
/// A file the turn wrote is attributed hunk by hunk: the turn's own
/// before-to-after diff says which new lines the agent added and which old
/// lines it removed, so a working-tree hunk made only of those lines is the
/// agent's and one made only of other lines is pre-existing. A file with no
/// record belongs to whoever was already working; a file that changed after
/// the write is mixed, hunk by hunk.
#[must_use]
pub fn working_tree(root: &Path, views: &[SectionView], edits: &[EditRecord]) -> ChangeSet {
    let mut records: BTreeMap<String, &EditRecord> = BTreeMap::new();
    for edit in edits {
        records.insert(relative_path(root, &edit.path), edit);
    }
    let mut entries = Vec::new();
    for file in views.iter().flat_map(|view| &view.files) {
        if entries.len() >= MAX_FILES {
            break;
        }
        entries.push(working_entry(root, file, records.get(&file.path).copied()));
    }
    let total: usize = views.iter().map(|view| view.files.len()).sum();
    let withheld = total.saturating_sub(entries.len());
    ChangeSet {
        scope: Scope::WorkingTree,
        entries,
        withheld: withheld_line(withheld, "file"),
    }
}

fn working_entry(root: &Path, file: &FileChange, record: Option<&EditRecord>) -> ChangeEntry {
    let current = std::fs::read(root.join(&file.path)).ok();
    let file_owner = owner(record, current.as_deref());
    let fingerprint = current.as_deref().map_or_else(String::new, digest);
    let Some(diff) = file.diff.as_ref() else {
        return ChangeEntry {
            path: file.path.clone(),
            owner: file_owner,
            note: file.note.clone(),
            hunks: Vec::new(),
            fingerprint,
            additions: file.additions,
            deletions: file.deletions,
        };
    };
    let proof = record.and_then(|record| turn_lines(root, &file.path, record));
    let (hunks, withheld) = cap_hunks(
        diff.hunks
            .iter()
            .map(|hunk| ChangeHunk {
                hunk: hunk.clone(),
                owner: hunk_owner(hunk, record.is_some(), file_owner, proof.as_ref()),
            })
            .collect(),
    );
    let (additions, deletions) = counts(&hunks);
    let entry = ChangeEntry {
        path: file.path.clone(),
        owner: file_owner,
        note: file.note.clone().or_else(|| {
            (file_owner == Owner::Mixed).then(|| "changed after the agent wrote it".to_owned())
        }),
        hunks,
        fingerprint,
        additions,
        deletions,
    };
    entry.with_withheld(withheld)
}

/// Every file git knows about, with at most one expanded into its hunks.
///
/// The list itself is cheap; a file's diff is read only when the person asks
/// for it, which is why an unexpanded entry owns no hunks and claims no
/// attribution. An expanded entry goes through the working-tree rule, so its
/// hunks are labelled from the turn's edit records exactly as in that scope.
#[must_use]
pub fn all_files(
    root: &Path,
    paths: &[String],
    expanded: Option<&FileChange>,
    edits: &[EditRecord],
) -> ChangeSet {
    let mut records: BTreeMap<String, &EditRecord> = BTreeMap::new();
    for edit in edits {
        records.insert(relative_path(root, &edit.path), edit);
    }
    let mut entries = Vec::new();
    let mut used = false;
    for path in paths.iter().take(MAX_ALL_FILES) {
        match expanded.filter(|file| &file.path == path) {
            Some(file) => {
                entries.push(working_entry(root, file, records.get(path).copied()));
                used = true;
            }
            None => entries.push(ChangeEntry {
                path: path.clone(),
                owner: Owner::Unknown,
                note: None,
                hunks: Vec::new(),
                fingerprint: String::new(),
                additions: 0,
                deletions: 0,
            }),
        }
    }
    // A request to expand a path the cap left out is still honoured: the
    // person asked for that file, not for the first five hundred.
    if let Some(file) = expanded.filter(|_| !used) {
        entries.push(working_entry(root, file, records.get(&file.path).copied()));
    }
    ChangeSet {
        scope: Scope::AllFiles,
        entries,
        withheld: withheld_line(paths.len().saturating_sub(MAX_ALL_FILES), "file"),
    }
}

impl ChangeEntry {
    fn with_withheld(mut self, withheld: Option<usize>) -> Self {
        if self.note.is_none() {
            self.note = withheld.and_then(|count| withheld_line(count, "hunk"));
        }
        self
    }
}

/// The added and removed line numbers of the turn's own edit.
struct TurnLines {
    added: BTreeSet<u32>,
    removed: BTreeSet<u32>,
}

fn turn_lines(root: &Path, path: &str, record: &EditRecord) -> Option<TurnLines> {
    let current = std::fs::read(root.join(path)).ok()?;
    if !record.holds(Some(&current)) {
        // The file changed after the write, so a diff from the before-image
        // would include someone else's edit and prove nothing per line.
        return None;
    }
    let before = record.before_text.as_deref()?;
    let after = std::str::from_utf8(&current).ok()?;
    let diff = text_diff(path, Some(before), after);
    Some(TurnLines {
        added: added_lines(&diff),
        removed: removed_lines(&diff),
    })
}

fn hunk_owner(hunk: &Hunk, recorded: bool, file_owner: Owner, proof: Option<&TurnLines>) -> Owner {
    if !recorded {
        return Owner::PreExisting;
    }
    if file_owner != Owner::Agent {
        return Owner::Mixed;
    }
    let Some(proof) = proof else {
        return Owner::Mixed;
    };
    let mut agent = 0usize;
    let mut other = 0usize;
    for line in &hunk.lines {
        match line.kind {
            DiffKind::Context => {}
            DiffKind::Add => {
                if line
                    .new_no
                    .is_some_and(|number| proof.added.contains(&number))
                {
                    agent += 1;
                } else {
                    other += 1;
                }
            }
            DiffKind::Remove => {
                if line
                    .old_no
                    .is_some_and(|number| proof.removed.contains(&number))
                {
                    agent += 1;
                } else {
                    other += 1;
                }
            }
        }
    }
    match (agent > 0, other > 0) {
        (true, false) => Owner::Agent,
        (false, true) => Owner::PreExisting,
        (true, true) => Owner::Mixed,
        (false, false) => Owner::PreExisting,
    }
}

/// The new-side numbers of every added line.
#[must_use]
pub fn added_lines(diff: &FileDiff) -> BTreeSet<u32> {
    diff.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter_map(|line| {
            (line.kind == DiffKind::Add)
                .then_some(line.new_no)
                .flatten()
        })
        .collect()
}

/// The old-side numbers of every removed line.
#[must_use]
pub fn removed_lines(diff: &FileDiff) -> BTreeSet<u32> {
    diff.hunks
        .iter()
        .flat_map(|hunk| &hunk.lines)
        .filter_map(|line| {
            (line.kind == DiffKind::Remove)
                .then_some(line.old_no)
                .flatten()
        })
        .collect()
}

/// The `@@` header a person reads for one hunk.
#[must_use]
pub fn hunk_label(hunk: &Hunk) -> String {
    let old = hunk
        .lines
        .iter()
        .filter(|line| line.kind != DiffKind::Add)
        .count();
    let new = hunk
        .lines
        .iter()
        .filter(|line| line.kind != DiffKind::Remove)
        .count();
    format!(
        "@@ -{},{} +{},{} @@",
        hunk.old_start, old, hunk.new_start, new
    )
}

/// One line of the change inspector's list.
///
/// The list is data, not styling: the screen and the scroll bound share it, so
/// a page of scrolling always moves exactly the lines that were drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeLine {
    /// A file heading.
    File {
        /// Index into [`ChangeSet::entries`].
        entry: usize,
    },
    /// Why the file has no hunks.
    Note {
        /// Index into [`ChangeSet::entries`].
        entry: usize,
    },
    /// A hunk heading.
    Hunk {
        /// Index into [`ChangeSet::entries`].
        entry: usize,
        /// Index into [`ChangeEntry::hunks`].
        hunk: usize,
    },
    /// One diff body line.
    Body {
        /// Index into [`ChangeSet::entries`].
        entry: usize,
        /// Index into [`ChangeEntry::hunks`].
        hunk: usize,
        /// Index into the hunk's lines.
        line: usize,
    },
    /// The blank line between files.
    Gap,
    /// What the caps withheld.
    Withheld,
}

/// The lines the inspector shows for one change view.
#[must_use]
pub fn view_lines(changes: &ChangeSet) -> Vec<ChangeLine> {
    let mut lines = Vec::new();
    for (entry, change) in changes.entries.iter().enumerate() {
        lines.push(ChangeLine::File { entry });
        if change.note.is_some() {
            lines.push(ChangeLine::Note { entry });
        }
        for (hunk, current) in change.hunks.iter().enumerate() {
            lines.push(ChangeLine::Hunk { entry, hunk });
            for line in 0..current.hunk.lines.len() {
                lines.push(ChangeLine::Body { entry, hunk, line });
            }
        }
        lines.push(ChangeLine::Gap);
    }
    if changes.withheld.is_some() {
        lines.push(ChangeLine::Withheld);
    }
    lines
}

/// Aligned old/new line indexes for a split (side-by-side) rendering.
///
/// A run of removals followed by additions pairs line by line; excess on
/// either side pairs with `None`, which the renderer draws blank. Context
/// lines pair with themselves. The pairing is only ever a presentation: the
/// unified [`view_lines`] order and every anchor stay exactly as they were.
#[must_use]
pub fn split_pairs(hunk: &Hunk) -> Vec<(Option<usize>, Option<usize>)> {
    let mut pairs = Vec::new();
    let mut index = 0;
    while index < hunk.lines.len() {
        match hunk.lines[index].kind {
            DiffKind::Context => {
                pairs.push((Some(index), Some(index)));
                index += 1;
            }
            DiffKind::Remove => {
                let start = index;
                while index < hunk.lines.len() && hunk.lines[index].kind == DiffKind::Remove {
                    index += 1;
                }
                let removes: Vec<usize> = (start..index).collect();
                let add_start = index;
                while index < hunk.lines.len() && hunk.lines[index].kind == DiffKind::Add {
                    index += 1;
                }
                let adds: Vec<usize> = (add_start..index).collect();
                for offset in 0..removes.len().max(adds.len()) {
                    pairs.push((removes.get(offset).copied(), adds.get(offset).copied()));
                }
            }
            DiffKind::Add => {
                pairs.push((None, Some(index)));
                index += 1;
            }
        }
    }
    pairs
}

/// How many lines [`view_lines`] draws when every hunk is split-paired.
///
/// The scroll bound must count what is drawn, or PageDown in a wide pane
/// could scroll past the last split row into blank space.
#[must_use]
pub fn split_view_line_count(changes: &ChangeSet) -> usize {
    let mut total = 0;
    for entry in &changes.entries {
        total += 1; // the file heading
        if entry.note.is_some() {
            total += 1;
        }
        for change in &entry.hunks {
            total += 1 + split_pairs(&change.hunk).len();
        }
        total += 1; // the gap after the file
    }
    if changes.withheld.is_some() {
        total += 1;
    }
    total
}

/// What an attach action puts in the draft for one hunk.
///
/// The reference names the range, the evidence's owner and the hunk's own
/// lines; the person types the correction below it and sends the whole draft.
#[must_use]
pub fn attachment_text(entry: &ChangeEntry, change: &ChangeHunk) -> String {
    let anchor = Anchor::of(&entry.path, &change.hunk);
    let mut text = format!("[{}  {}]\n", anchor.range_label(), change.owner.word());
    for line in &change.hunk.lines {
        text.push(match line.kind {
            DiffKind::Add => '+',
            DiffKind::Remove => '-',
            DiffKind::Context => ' ',
        });
        text.push_str(&line.text);
        text.push('\n');
    }
    text
}

fn cap_hunks(hunks: Vec<ChangeHunk>) -> (Vec<ChangeHunk>, Option<usize>) {
    if hunks.len() <= MAX_HUNKS {
        return (hunks, None);
    }
    let withheld = hunks.len() - MAX_HUNKS;
    (hunks.into_iter().take(MAX_HUNKS).collect(), Some(withheld))
}

fn counts(hunks: &[ChangeHunk]) -> (usize, usize) {
    let mut additions = 0;
    let mut deletions = 0;
    for line in hunks.iter().flat_map(|change| &change.hunk.lines) {
        match line.kind {
            DiffKind::Add => additions += 1,
            DiffKind::Remove => deletions += 1,
            DiffKind::Context => {}
        }
    }
    (additions, deletions)
}

fn withheld_line(count: usize, noun: &str) -> Option<String> {
    (count > 0).then(|| {
        let noun = if count == 1 {
            noun.to_owned()
        } else {
            format!("{noun}s")
        };
        format!("{count} more {noun} withheld")
    })
}

/// Diff two texts into unified hunks, with three lines of context.
///
/// `before` is `None` for a file the agent created. The diff is line-based and
/// ignores whether either side ended with a newline, which is the same
/// granularity the working-tree view uses.
#[must_use]
pub fn text_diff(path: &str, before: Option<&str>, after: &str) -> FileDiff {
    let old: Vec<&str> = before.unwrap_or_default().lines().collect();
    let new: Vec<&str> = after.lines().collect();
    let hunks = if old.len() + new.len() > MAX_DIFF_LINES {
        whole_region(&old, &new)
    } else {
        match steps(&old, &new) {
            Some(steps) => to_hunks(&steps, &old, &new),
            None => whole_region(&old, &new),
        }
    };
    FileDiff {
        path: path.to_owned(),
        hunks,
    }
}

/// One line-level edit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    /// The line is on both sides.
    Equal { old: usize, new: usize },
    /// The line is only on the old side.
    Remove { old: usize },
    /// The line is only on the new side.
    Add { new: usize },
}

/// Myers' shortest edit script, or `None` when it would exceed the bound.
///
/// `v` only ever addresses `k` in `[-d, d]`, so it is sized to the bound rather
/// than to the file: a large file in the fallback path allocates nothing.
fn steps(old: &[&str], new: &[&str]) -> Option<Vec<Step>> {
    let n = old.len();
    let m = new.len();
    if n == 0 && m == 0 {
        return Some(Vec::new());
    }
    let limit = MAX_EDIT_DISTANCE;
    let offset = limit as isize;
    let mut v = vec![0isize; 2 * limit + 1];
    let mut trace: Vec<Vec<isize>> = Vec::new();
    for d in 0..=limit {
        trace.push(v.clone());
        let d = d as isize;
        let mut k = -d;
        while k <= d {
            let index = (offset + k) as usize;
            let down = k == -d || (k != d && v[index - 1] < v[index + 1]);
            let mut x = if down { v[index + 1] } else { v[index - 1] + 1 };
            let mut y = x - k;
            while x >= 0
                && y >= 0
                && (x as usize) < n
                && (y as usize) < m
                && old[x as usize] == new[y as usize]
            {
                x += 1;
                y += 1;
            }
            v[index] = x;
            if x as usize >= n && y as usize >= m {
                return Some(backtrack(&trace, n, m, d, offset));
            }
            k += 2;
        }
    }
    None
}

fn backtrack(trace: &[Vec<isize>], n: usize, m: usize, end: isize, offset: isize) -> Vec<Step> {
    let mut steps = Vec::new();
    let (mut x, mut y) = (n as isize, m as isize);
    for d in (0..=end).rev() {
        let v = &trace[d as usize];
        let k = x - y;
        let index = (offset + k) as usize;
        let down = k == -d || (k != d && v[index - 1] < v[index + 1]);
        let previous = if down { k + 1 } else { k - 1 };
        let previous_x = v[(offset + previous) as usize];
        let previous_y = previous_x - previous;
        while x > previous_x && y > previous_y {
            steps.push(Step::Equal {
                old: (x - 1) as usize,
                new: (y - 1) as usize,
            });
            x -= 1;
            y -= 1;
        }
        if d > 0 {
            if down {
                steps.push(Step::Add {
                    new: (y - 1) as usize,
                });
            } else {
                steps.push(Step::Remove {
                    old: (x - 1) as usize,
                });
            }
            x = previous_x;
            y = previous_y;
        }
    }
    steps.reverse();
    steps
}

/// Group changes into hunks, keeping three lines of context and merging
/// changes whose context windows touch.
fn to_hunks(steps: &[Step], old: &[&str], new: &[&str]) -> Vec<Hunk> {
    let mut include = vec![false; steps.len()];
    for (index, step) in steps.iter().enumerate() {
        if matches!(step, Step::Equal { .. }) {
            continue;
        }
        let start = index.saturating_sub(CONTEXT);
        let end = (index + CONTEXT + 1).min(steps.len());
        include[start..end].fill(true);
    }

    let mut hunks = Vec::new();
    let mut index = 0;
    while index < steps.len() {
        if !include[index] {
            index += 1;
            continue;
        }
        let start = index;
        while index < steps.len() && include[index] {
            index += 1;
        }
        hunks.push(hunk_of(&steps[start..index], old, new, start, steps));
    }
    hunks
}

/// Build one hunk from a contiguous run of steps.
///
/// `new_start` follows git's zero-count convention: a hunk that begins on a
/// removal starts at the new-side line the removal would occupy, and one that
/// begins on an addition starts at the line before it.
fn hunk_of(steps: &[Step], old: &[&str], new: &[&str], start: usize, all: &[Step]) -> Hunk {
    let old_before = all[..start]
        .iter()
        .filter(|step| matches!(step, Step::Equal { .. } | Step::Remove { .. }))
        .count() as u32;
    let new_before = all[..start]
        .iter()
        .filter(|step| matches!(step, Step::Equal { .. } | Step::Add { .. }))
        .count() as u32;
    let (old_start, new_start) = match &steps[0] {
        Step::Equal { old, new } => (*old as u32 + 1, *new as u32 + 1),
        Step::Remove { old } => (*old as u32 + 1, new_before + 1),
        Step::Add { .. } => (old_before, new_before + 1),
    };
    let mut lines = Vec::with_capacity(steps.len());
    for step in steps {
        match *step {
            Step::Equal { old: o, new: n } => lines.push(DiffLine {
                kind: DiffKind::Context,
                old_no: Some(o as u32 + 1),
                new_no: Some(n as u32 + 1),
                text: old[o].to_owned(),
            }),
            Step::Remove { old: o } => lines.push(DiffLine {
                kind: DiffKind::Remove,
                old_no: Some(o as u32 + 1),
                new_no: None,
                text: old[o].to_owned(),
            }),
            Step::Add { new: n } => lines.push(DiffLine {
                kind: DiffKind::Add,
                old_no: None,
                new_no: Some(n as u32 + 1),
                text: new[n].to_owned(),
            }),
        }
    }
    Hunk {
        old_start,
        new_start,
        lines,
    }
}

/// One hunk covering everything between the common prefix and suffix.
///
/// This is the fallback for a file too large for Myers, and for a diff whose
/// edit script would be too long; it overstates the hunk but never hides a
/// change.
fn whole_region(old: &[&str], new: &[&str]) -> Vec<Hunk> {
    let mut prefix = 0;
    while prefix < old.len() && prefix < new.len() && old[prefix] == new[prefix] {
        prefix += 1;
    }
    let mut suffix = 0;
    while suffix + prefix < old.len()
        && suffix + prefix < new.len()
        && old[old.len() - 1 - suffix] == new[new.len() - 1 - suffix]
    {
        suffix += 1;
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    if prefix >= old_end && prefix >= new_end {
        return Vec::new();
    }
    let mut steps = Vec::new();
    for old_index in prefix..old_end {
        steps.push(Step::Remove { old: old_index });
    }
    for new_index in prefix..new_end {
        steps.push(Step::Add { new: new_index });
    }
    if steps.is_empty() {
        return Vec::new();
    }
    vec![hunk_of(&steps, old, new, 0, &steps)]
}

/// The hunk's fingerprint: its path and line text, context included.
///
/// The line numbers are deliberately not part of it, so the same hunk found a
/// few lines lower is still recognisable. The file digest is not part of it
/// either, so an unrelated edit elsewhere in the file does not make a comment
/// stale; the context text is, so an identical addition in different code does
/// not match by accident.
fn hunk_fingerprint(path: &str, hunk: &Hunk) -> String {
    let mut hasher = Sha256::new();
    hasher.update(path.as_bytes());
    hasher.update(b"\0");
    for line in &hunk.lines {
        hasher.update(match line.kind {
            DiffKind::Context => b" ",
            DiffKind::Add => b"+",
            DiffKind::Remove => b"-",
        });
        hasher.update(line.text.as_bytes());
        hasher.update(b"\n");
    }
    hex(&hasher.finalize())
}

fn digest(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex(&hasher.finalize())
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// `path` relative to `root`, `/`-separated, with `root` itself named `.`.
fn relative_path(root: &Path, path: &Path) -> String {
    let Ok(relative) = path.strip_prefix(root) else {
        return path.to_string_lossy().replace('\\', "/");
    };
    if relative.as_os_str().is_empty() {
        return ".".to_owned();
    }
    relative.to_string_lossy().replace('\\', "/")
}

/// A collection running on its own thread.
///
/// Dropping the job abandons the answer; the thread finishes its git run and
/// its send fails, which is cheaper than cancelling a process mid-collection
/// and cannot leave a half-parsed view behind.
#[derive(Debug)]
pub struct Job {
    receiver: mpsc::Receiver<Outcome>,
    /// The request number the screen is waiting for; a newer request replaces
    /// the job, so a stale answer must be dropped rather than painted.
    pub generation: u64,
}

impl Job {
    /// Apply the answer without blocking, when it has arrived.
    #[must_use]
    pub fn try_recv(&self) -> Option<Outcome> {
        self.receiver.try_recv().ok()
    }

    /// Wait at most `timeout` for the answer.
    #[must_use]
    pub fn recv_timeout(&self, timeout: std::time::Duration) -> Option<Outcome> {
        self.receiver.recv_timeout(timeout).ok()
    }
}

/// What one collection produced.
#[derive(Debug)]
pub struct Outcome {
    /// The request number, so a superseded answer is recognisable.
    pub generation: u64,
    /// The `/diff` sections, for a working-tree request.
    pub views: Option<Vec<SectionView>>,
    /// The inspector's view of the same collection.
    pub changes: ChangeSet,
    /// Why the collection failed as a whole, e.g. no repository.
    pub error: Option<String>,
}

/// What to collect and where.
#[derive(Debug, Clone)]
pub enum Request {
    /// The working tree, for the transcript and the inspector.
    WorkingTree {
        /// Directory git runs in.
        root: PathBuf,
        /// Which sections to read.
        sections: Vec<DiffSection>,
        /// The palette the rendered lines are coloured with.
        theme: DiffTheme,
        /// This turn's edit records, for attribution.
        edits: Vec<EditRecord>,
    },
    /// Only the files this turn wrote.
    ThisTurn {
        /// Directory the paths are relative to.
        root: PathBuf,
        /// This turn's edit records.
        edits: Vec<EditRecord>,
    },
    /// Every file git knows about, with one optionally expanded.
    AllFiles {
        /// Directory the paths are relative to.
        root: PathBuf,
        /// The path to expand into its hunks, when one is selected.
        expand: Option<String>,
        /// The palette the expanded file's rendered lines are coloured with.
        theme: DiffTheme,
        /// This turn's edit records, for attribution.
        edits: Vec<EditRecord>,
    },
}

/// Start collecting on a thread of its own.
#[must_use]
pub fn spawn(generation: u64, request: Request) -> Job {
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(collect(generation, request));
    });
    Job {
        receiver,
        generation,
    }
}

fn collect(generation: u64, request: Request) -> Outcome {
    match request {
        Request::ThisTurn { root, edits } => Outcome {
            generation,
            views: None,
            changes: this_turn(&root, &edits),
            error: None,
        },
        Request::WorkingTree {
            root,
            sections,
            theme,
            edits,
        } => match diff_source::collect(&root, &sections, diff_source::RENDER_WIDTH, &theme) {
            Ok(views) => {
                let changes = working_tree(&root, &views, &edits);
                Outcome {
                    generation,
                    views: Some(views),
                    changes,
                    error: None,
                }
            }
            Err(error) => Outcome {
                generation,
                views: None,
                changes: ChangeSet {
                    scope: Scope::WorkingTree,
                    entries: Vec::new(),
                    withheld: None,
                },
                error: Some(error.to_string()),
            },
        },
        Request::AllFiles {
            root,
            expand,
            theme,
            edits,
        } => match diff_source::list_files(&root) {
            Ok(paths) => {
                let expanded = expand.as_deref().and_then(|path| {
                    diff_source::collect_path(&root, path, diff_source::RENDER_WIDTH, &theme).ok()
                });
                Outcome {
                    generation,
                    views: None,
                    changes: all_files(&root, &paths, expanded.as_ref(), &edits),
                    error: None,
                }
            }
            Err(error) => Outcome {
                generation,
                views: None,
                changes: ChangeSet {
                    scope: Scope::AllFiles,
                    entries: Vec::new(),
                    withheld: None,
                },
                error: Some(error.to_string()),
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<&str> {
        text.lines().collect()
    }

    /// Apply a script to the old side and check it reproduces the new side.
    fn assert_reproduces(old: &str, new: &str) {
        let old_lines = lines(old);
        let new_lines = lines(new);
        let script = steps(&old_lines, &new_lines)
            .unwrap_or_else(|| panic!("edit script for {old:?} -> {new:?}"));
        let mut rebuilt = Vec::new();
        for step in &script {
            match *step {
                Step::Equal { old: index, .. } => rebuilt.push(old_lines[index]),
                Step::Remove { .. } => {}
                Step::Add { new: index } => rebuilt.push(new_lines[index]),
            }
        }
        assert_eq!(rebuilt, new_lines, "script for {old:?} -> {new:?}");
        let removed = script
            .iter()
            .filter(|step| matches!(step, Step::Remove { .. }))
            .count();
        let added = script
            .iter()
            .filter(|step| matches!(step, Step::Add { .. }))
            .count();
        assert_eq!(
            old_lines.len() - removed + added,
            new_lines.len(),
            "line accounting for {old:?} -> {new:?}"
        );
    }

    #[test]
    fn the_edit_script_reconstructs_the_new_side() {
        assert_reproduces("", "");
        assert_reproduces("", "a\nb\n");
        assert_reproduces("a\nb\n", "");
        assert_reproduces("a\nb\nc\n", "a\nB\nc\n");
        assert_reproduces("a\nb\nc\n", "x\nb\ny\n");
        assert_reproduces("one\ntwo\nthree\n", "one\nthree\n");
        assert_reproduces("one\nthree\n", "one\ntwo\nthree\n");
        assert_reproduces("a\na\na\n", "a\na\n");
        assert_reproduces("héllo\nwörld\n", "héllo\nwörld\n!");
        assert_reproduces("1\n2\n3\n4\n5\n6\n", "1\n3\n5\n7\n");
    }

    #[test]
    fn a_changed_line_is_one_hunk_with_three_lines_of_context() {
        let old: String = (0..10).map(|line| format!("line {line}\n")).collect();
        let mut new: Vec<String> = (0..10).map(|line| format!("line {line}")).collect();
        new[5] = "changed".to_owned();
        let new = new.join("\n");
        let diff = text_diff("a.txt", Some(&old), &format!("{new}\n"));

        assert_eq!(diff.hunks.len(), 1);
        let hunk = &diff.hunks[0];
        assert_eq!(hunk.new_start, 3, "three context lines before line 6");
        assert_eq!(
            hunk.lines
                .iter()
                .filter(|line| line.kind == DiffKind::Context)
                .count(),
            6
        );
        assert_eq!(
            hunk.lines
                .iter()
                .find(|line| line.kind == DiffKind::Add)
                .map(|line| line.text.as_str()),
            Some("changed")
        );
        let numbers: Vec<u32> = hunk.lines.iter().filter_map(|line| line.new_no).collect();
        assert_eq!(numbers, (3..=9).collect::<Vec<u32>>());
    }

    #[test]
    fn distant_changes_are_two_hunks_and_near_ones_share_a_hunk() {
        let old: String = (0..30).map(|line| format!("line {line}\n")).collect();
        let mut far: Vec<String> = (0..30).map(|line| format!("line {line}")).collect();
        far[0] = "first".to_owned();
        far[29] = "last".to_owned();
        assert_eq!(text_diff("a", Some(&old), &far.join("\n")).hunks.len(), 2);

        let mut near: Vec<String> = (0..30).map(|line| format!("line {line}")).collect();
        near[10] = "ten".to_owned();
        near[13] = "thirteen".to_owned();
        assert_eq!(text_diff("a", Some(&old), &near.join("\n")).hunks.len(), 1);
    }

    #[test]
    fn a_new_file_is_one_all_added_hunk_starting_at_one() {
        let diff = text_diff("new.txt", None, "a\nb\n");
        assert_eq!(diff.hunks.len(), 1);
        assert_eq!(diff.hunks[0].new_start, 1);
        assert_eq!(diff.hunks[0].old_start, 0);
        assert_eq!(diff.hunks[0].lines.len(), 2);
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .all(|line| line.kind == DiffKind::Add)
        );
    }

    #[test]
    fn an_unchanged_file_has_no_hunks() {
        assert!(text_diff("a", Some("x\ny\n"), "x\ny\n").hunks.is_empty());
    }

    #[test]
    fn a_hunk_that_starts_on_a_removal_still_names_the_new_side() {
        let diff = text_diff("a", Some("one\ntwo\nthree\n"), "one\nthree\n");
        let hunk = &diff.hunks[0];
        assert_eq!(hunk.old_start, 1);
        assert_eq!(hunk.new_start, 1);
        assert_eq!(hunk.lines[0].kind, DiffKind::Context);
        assert_eq!(
            hunk.lines
                .iter()
                .find(|line| line.kind == DiffKind::Remove)
                .map(|line| line.text.as_str()),
            Some("two")
        );
    }

    #[test]
    fn the_whole_region_fallback_never_hides_a_change() {
        let old = ["a", "b", "c", "d"];
        let new = ["a", "X", "c", "d"];
        let hunks = whole_region(&old, &new);
        assert_eq!(hunks.len(), 1);
        assert!(
            hunks[0]
                .lines
                .iter()
                .any(|line| line.kind == DiffKind::Add && line.text == "X")
        );
        assert!(
            hunks[0]
                .lines
                .iter()
                .any(|line| line.kind == DiffKind::Remove && line.text == "b")
        );
    }

    #[test]
    fn an_anchor_keeps_its_fingerprint_when_the_hunk_moves() {
        let base = "a\nb\nc\nd\ne\nf\n";
        let edited = "a\nb\nc\nZ\nd\ne\nf\n";
        let moved = text_diff("src/app.rs", Some(base), edited);
        let lower_old = format!("1\n2\n3\n{base}");
        let lower_new = format!("1\n2\n3\n{edited}");
        let lower = text_diff("src/app.rs", Some(&lower_old), &lower_new);
        let first = Anchor::of("src/app.rs", &moved.hunks[0]);
        let second = Anchor::of("src/app.rs", &lower.hunks[0]);
        assert!(first.same_hunk(&second));
        assert_ne!(first.new_start, second.new_start);
        assert_ne!(first.range_label(), second.range_label());
    }

    #[test]
    fn a_changed_hunk_is_not_the_same_anchor() {
        let first = text_diff("a", Some("x\n"), "x\ny\n");
        let second = text_diff("a", Some("x\n"), "x\nz\n");
        assert!(!Anchor::of("a", &first.hunks[0]).same_hunk(&Anchor::of("a", &second.hunks[0])));
    }

    #[test]
    fn the_turn_view_diffs_only_the_turns_edit_and_names_the_owner() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\nTHREE\n").expect("write");
        let record = EditRecord {
            path: path.clone(),
            before_sha: Some(digest(b"one\ntwo\nthree\n")),
            after_sha: Some(digest(b"one\ntwo\nTHREE\n")),
            before_text: Some("one\ntwo\nthree\n".to_owned()),
        };
        let set = this_turn(temp.path(), &[record]);
        assert_eq!(set.entries.len(), 1);
        let entry = &set.entries[0];
        assert_eq!(entry.path, "a.txt");
        assert_eq!(entry.owner, Owner::Agent);
        assert_eq!(entry.hunks.len(), 1);
        assert_eq!(entry.hunks[0].owner, Owner::Agent);
        assert_eq!((entry.additions, entry.deletions), (1, 1));
        assert_eq!(entry.fingerprint, digest(b"one\ntwo\nTHREE\n"));
        assert!(set.revision().len() == 64);
    }

    #[test]
    fn a_file_changed_after_the_write_is_mixed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\nTHREE!\n").expect("write");
        let record = EditRecord {
            path: path.clone(),
            before_sha: Some(digest(b"one\ntwo\nthree\n")),
            after_sha: Some(digest(b"one\ntwo\nTHREE\n")),
            before_text: Some("one\ntwo\nthree\n".to_owned()),
        };
        let set = this_turn(temp.path(), &[record]);
        let entry = &set.entries[0];
        assert_eq!(entry.owner, Owner::Mixed);
        assert!(entry.hunks.iter().all(|hunk| hunk.owner == Owner::Mixed));
    }

    #[test]
    fn a_deleted_file_is_one_note_and_still_attributed() {
        let temp = tempfile::tempdir().expect("tempdir");
        let record = EditRecord {
            path: temp.path().join("gone.txt"),
            before_sha: Some(digest(b"a\nb\nc\n")),
            after_sha: None,
            before_text: Some("a\nb\nc\n".to_owned()),
        };
        let set = this_turn(temp.path(), &[record]);
        let entry = &set.entries[0];
        assert_eq!(entry.owner, Owner::Agent);
        assert_eq!(entry.note.as_deref(), Some("deleted"));
        assert_eq!(entry.deletions, 3);
    }

    #[test]
    fn a_binary_file_is_one_note() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a.bin");
        std::fs::write(&path, [0u8, 159, 146, 150]).expect("write");
        let record = EditRecord {
            path: path.clone(),
            before_sha: None,
            after_sha: Some(digest(&std::fs::read(&path).expect("read"))),
            before_text: None,
        };
        let set = this_turn(temp.path(), &[record]);
        assert_eq!(
            set.entries[0].note.as_deref(),
            Some("binary file; no textual diff")
        );
        assert!(set.entries[0].hunks.is_empty());
    }

    fn section(path: &str, diff: FileDiff) -> SectionView {
        let (additions, deletions) = counts(
            &diff
                .hunks
                .iter()
                .map(|hunk| ChangeHunk {
                    hunk: hunk.clone(),
                    owner: Owner::Unknown,
                })
                .collect::<Vec<_>>(),
        );
        SectionView {
            section: DiffSection::Unstaged,
            file_count: 1,
            additions,
            deletions,
            files: vec![FileChange {
                path: path.to_owned(),
                rendered: Vec::new(),
                note: None,
                additions,
                deletions,
                diff: Some(diff),
            }],
            withheld_files: 0,
            withheld_lines: 0,
        }
    }

    #[test]
    fn the_working_tree_separates_the_agents_hunk_from_the_users() {
        let temp = tempfile::tempdir().expect("tempdir");
        let head: String = (0..20).map(|line| format!("line {line}\n")).collect();
        let mut before: Vec<String> = (0..20).map(|line| format!("line {line}")).collect();
        before[2] = "user 2".to_owned();
        let mut current = before.clone();
        current[12] = "agent 12".to_owned();
        let before_text = before.join("\n") + "\n";
        let current_text = current.join("\n") + "\n";
        std::fs::write(temp.path().join("a.txt"), &current_text).expect("write");

        let record = EditRecord {
            path: temp.path().join("a.txt"),
            before_sha: Some(digest(before_text.as_bytes())),
            after_sha: Some(digest(current_text.as_bytes())),
            before_text: Some(before_text),
        };
        let view = section("a.txt", text_diff("a.txt", Some(&head), &current_text));
        let set = working_tree(temp.path(), &[view], &[record]);
        let entry = &set.entries[0];
        assert_eq!(entry.owner, Owner::Agent);
        let owners: Vec<Owner> = entry.hunks.iter().map(|hunk| hunk.owner).collect();
        assert_eq!(
            owners,
            [Owner::PreExisting, Owner::Agent],
            "the user's hunk stays theirs and the agent's is proved"
        );
    }

    #[test]
    fn a_working_tree_file_with_no_record_is_pre_existing() {
        let temp = tempfile::tempdir().expect("tempdir");
        std::fs::write(temp.path().join("a.txt"), "x\n").expect("write");
        let view = section("a.txt", text_diff("a.txt", Some("y\n"), "x\n"));
        let set = working_tree(temp.path(), &[view], &[]);
        assert_eq!(set.entries[0].owner, Owner::PreExisting);
        assert!(
            set.entries[0]
                .hunks
                .iter()
                .all(|hunk| hunk.owner == Owner::PreExisting)
        );
    }

    #[test]
    fn the_owner_matrix_follows_the_recorded_digests() {
        let bytes = b"after\n";
        let record = EditRecord {
            path: PathBuf::from("/repo/a.txt"),
            before_sha: Some("before".to_owned()),
            after_sha: Some(digest(bytes)),
            before_text: Some("before\n".to_owned()),
        };
        assert_eq!(owner(Some(&record), Some(bytes)), Owner::Agent);
        assert_eq!(owner(Some(&record), Some(b"changed\n")), Owner::Mixed);
        assert_eq!(owner(Some(&record), None), Owner::Mixed);
        assert_eq!(owner(None, Some(bytes)), Owner::PreExisting);
        let deleted = EditRecord {
            after_sha: None,
            ..record.clone()
        };
        assert_eq!(owner(Some(&deleted), None), Owner::Agent);
        assert_eq!(owner(Some(&deleted), Some(b"x")), Owner::Mixed);
    }

    fn recent() -> ChangeEntry {
        ChangeEntry {
            path: "src/a.rs".to_owned(),
            owner: Owner::Agent,
            note: None,
            hunks: vec![ChangeHunk {
                hunk: text_diff("src/a.rs", Some("one\ntwo\n"), "one\nchanged\nthree\n")
                    .hunks
                    .remove(0),
                owner: Owner::Agent,
            }],
            fingerprint: "f".to_owned(),
            additions: 1,
            deletions: 1,
        }
    }

    #[test]
    fn the_view_list_names_files_hunks_and_each_body_line() {
        let entry = recent();
        let set = ChangeSet {
            scope: Scope::ThisTurn,
            entries: vec![entry],
            withheld: Some("2 more files withheld".to_owned()),
        };
        let lines = view_lines(&set);
        assert_eq!(lines[0], ChangeLine::File { entry: 0 });
        assert_eq!(lines[1], ChangeLine::Hunk { entry: 0, hunk: 0 });
        let bodies = lines
            .iter()
            .filter(|line| matches!(line, ChangeLine::Body { .. }))
            .count();
        assert_eq!(bodies, set.entries[0].hunks[0].hunk.lines.len());
        assert_eq!(lines.last(), Some(&ChangeLine::Withheld));
        assert_eq!(
            view_lines(&ChangeSet {
                scope: Scope::ThisTurn,
                entries: Vec::new(),
                withheld: None
            }),
            []
        );
    }

    #[test]
    fn split_pairs_align_removals_with_the_additions_that_replace_them() {
        // one (context), two -> changed (pair), three (added, unpaired).
        let entry = recent();
        let hunk = &entry.hunks[0].hunk;
        let pairs = split_pairs(hunk);
        let text = |index: Option<usize>| index.map(|index| hunk.lines[index].text.as_str());
        let rendered: Vec<(Option<&str>, Option<&str>)> = pairs
            .iter()
            .map(|(old, new)| (text(*old), text(*new)))
            .collect();
        assert_eq!(
            rendered,
            vec![
                (Some("one"), Some("one")),
                (Some("two"), Some("changed")),
                (None, Some("three")),
            ]
        );
        // Two refusals and one addition line up with one blank side.
        let removed = text_diff("src/a.rs", Some("one\ntwo\nthree\n"), "one\n")
            .hunks
            .remove(0);
        let pairs = split_pairs(&removed)
            .into_iter()
            .map(|(old, new)| {
                (
                    old.map(|i| removed.lines[i].text.as_str()),
                    new.map(|i| removed.lines[i].text.as_str()),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            pairs,
            vec![
                (Some("one"), Some("one")),
                (Some("two"), None),
                (Some("three"), None)
            ]
        );
    }

    #[test]
    fn a_hunk_header_names_both_ranges() {
        let entry = recent();
        let label = hunk_label(&entry.hunks[0].hunk);
        assert!(label.starts_with("@@ -1,"), "{label}");
        assert!(label.contains("+1,"), "{label}");
        assert!(label.ends_with(" @@"), "{label}");
    }

    #[test]
    fn the_all_files_list_claims_no_hunks_until_one_is_expanded() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        let set = all_files(temp.path(), &paths, None, &[]);
        assert_eq!(set.scope, Scope::AllFiles);
        assert_eq!(set.entries.len(), 2);
        assert!(
            set.entries
                .iter()
                .all(|entry| entry.owner == Owner::Unknown && entry.hunks.is_empty())
        );
        assert_eq!(set.withheld, None);
        assert_eq!(view_lines(&set)[0], ChangeLine::File { entry: 0 });
    }

    #[test]
    fn the_all_files_list_reports_what_the_cap_withheld() {
        let temp = tempfile::tempdir().expect("tempdir");
        let paths: Vec<String> = (0..=MAX_ALL_FILES)
            .map(|index| format!("f{index}.rs"))
            .collect();
        let set = all_files(temp.path(), &paths, None, &[]);
        assert_eq!(set.entries.len(), MAX_ALL_FILES);
        assert_eq!(set.withheld.as_deref(), Some("1 more file withheld"));
    }

    #[test]
    fn an_expanded_all_files_entry_gets_its_hunks_and_owner() {
        let temp = tempfile::tempdir().expect("tempdir");
        let path = temp.path().join("a.txt");
        std::fs::write(&path, "one\ntwo\nTHREE\n").expect("write");
        let record = EditRecord {
            path: path.clone(),
            before_sha: Some(digest(b"one\ntwo\nthree\n")),
            after_sha: Some(digest(b"one\ntwo\nTHREE\n")),
            before_text: Some("one\ntwo\nthree\n".to_owned()),
        };
        let file = FileChange {
            path: "a.txt".to_owned(),
            rendered: Vec::new(),
            note: None,
            additions: 1,
            deletions: 1,
            diff: Some(text_diff(
                "a.txt",
                Some("one\ntwo\nthree\n"),
                "one\ntwo\nTHREE\n",
            )),
        };
        let set = all_files(temp.path(), &["a.txt".to_owned()], Some(&file), &[record]);
        let entry = &set.entries[0];
        assert_eq!(entry.owner, Owner::Agent);
        assert_eq!(entry.hunks.len(), 1);
        assert_eq!(entry.hunks[0].owner, Owner::Agent);
        assert_eq!((entry.additions, entry.deletions), (1, 1));
    }

    #[test]
    fn an_expanded_path_the_cap_left_out_is_still_shown() {
        let temp = tempfile::tempdir().expect("tempdir");
        let file = FileChange {
            path: "z.rs".to_owned(),
            rendered: Vec::new(),
            note: Some("no changes in this file".to_owned()),
            additions: 0,
            deletions: 0,
            diff: None,
        };
        let set = all_files(temp.path(), &["a.rs".to_owned()], Some(&file), &[]);
        assert_eq!(set.entries.len(), 2);
        assert_eq!(set.entries[1].path, "z.rs");
        assert_eq!(
            set.entries[1].note.as_deref(),
            Some("no changes in this file")
        );
        assert!(set.entries[1].hunks.is_empty());
    }

    #[test]
    fn the_attachment_names_the_range_owner_and_lines() {
        let entry = recent();
        let text = attachment_text(&entry, &entry.hunks[0]);
        assert!(text.starts_with("[src/a.rs:"), "{text}");
        assert!(text.contains("  agent]\n"), "{text}");
        assert!(text.contains("+changed"), "{text}");
        assert!(text.contains("-two"), "{text}");
        assert!(text.ends_with('\n'));
    }
}
