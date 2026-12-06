//! The optional workspace layout: a session rail, the conversation and one
//! inspector.
//!
//! The state here is pure and terminal-free, so the layout decisions the width
//! bands make can be checked without a terminal. The live app owns one of
//! these; classic mode simply leaves [`WorkspaceState::open`] false and every
//! existing key keeps its meaning.
//!
//! The three bands come from the release plan: a wide screen keeps the rail and
//! the inspector beside the conversation, a medium screen replaces the rail
//! with the inspector drawer, and a narrow screen shows one reading pane at a
//! time with one Back action restoring the conversation.

use crate::change::{Anchor, ChangeEntry, ChangeHunk, ChangeSet, Scope};
use crate::transcript::{Row, RowKind};

/// Width of the project/session rail, in cells.
pub const RAIL_WIDTH: u16 = 24;
/// Width of the inspector pane when it shares the body, in cells.
pub const INSPECTOR_WIDTH: u16 = 40;
/// A body narrower than this keeps one reading pane at a time.
pub const NARROW_BELOW: u16 = 100;
/// A body at least this wide keeps the rail beside the conversation.
pub const WIDE_FROM: u16 = 144;

/// How much room the body has for panes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    /// 144 columns or more: rail, conversation and inspector side by side.
    Wide,
    /// 100 to 143 columns: conversation and inspector; the rail is a drawer.
    Medium,
    /// Below 100 columns: one reading pane at a time.
    Narrow,
}

impl Band {
    /// The band a body of `width` cells uses.
    #[must_use]
    pub fn of(width: u16) -> Self {
        if width >= WIDE_FROM {
            Self::Wide
        } else if width >= NARROW_BELOW {
            Self::Medium
        } else {
            Self::Narrow
        }
    }

    /// Whether this band has room for the rail beside the conversation.
    #[must_use]
    pub fn has_rail(self) -> bool {
        self == Self::Wide
    }

    /// Whether the inspector shares the body rather than replacing it.
    #[must_use]
    pub fn has_side_pane(self) -> bool {
        self != Self::Narrow
    }
}

/// Which workspace pane the inspection actions address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pane {
    /// The project/session rail.
    Rail,
    /// The conversation.
    Conversation,
    /// The evidence pane.
    Inspector,
}

impl Pane {
    /// The name the footer and palette use.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rail => "sessions",
            Self::Conversation => "conversation",
            Self::Inspector => "inspector",
        }
    }
}

/// What the inspector shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Inspector {
    /// The selected transcript row's evidence.
    Row,
    /// The change view: files, hunks and who wrote them.
    Changes,
    /// The checks view: what each shell call did and whether it is still fresh.
    Checks,
    /// The background processes a turn started.
    Processes,
    /// A file the transcript names, around the line it names.
    File,
}

/// How a pinned hunk relates to the change view on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnchorState {
    /// Nothing is pinned.
    None,
    /// The pinned hunk is present at the range it was pinned at.
    Fresh(Anchor),
    /// The same hunk text is present at a different range.
    Moved(Anchor),
    /// The file is in the view but the hunk's text is gone.
    Stale,
    /// The file is no longer in the view.
    Gone,
}

impl AnchorState {
    /// The one word the inspector heading shows.
    #[must_use]
    pub fn word(&self) -> &'static str {
        match self {
            Self::None => "not pinned",
            Self::Fresh(_) => "fresh",
            Self::Moved(_) => "moved",
            Self::Stale => "stale",
            Self::Gone => "gone",
        }
    }
}

/// What a rail row says about the session's current state.
///
/// Only the session in this process has live turn state. Every other row is
/// limited to what the journal can prove: a tool call that started and never
/// finished. A row with no evidence claims nothing beyond `saved`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RailState {
    /// This session's turn is working.
    Working,
    /// This session's turn is waiting for an approval, with its command.
    Waiting(String),
    /// This session's last turn failed.
    Failed,
    /// This session's last turn was stopped.
    Cancelled,
    /// Another session's newest turn has a call that never reported an end.
    Unfinished(String),
    /// Nothing beyond a stored session is known.
    Saved,
    /// The person folded the attention marker; the request is still pending.
    Hidden,
}

impl RailState {
    /// The state word the rail appends to the path, when it has one.
    #[must_use]
    pub fn word(&self) -> Option<String> {
        match self {
            Self::Working => Some("working".to_owned()),
            Self::Waiting(command) => Some(format!("needs input: {command}")),
            Self::Failed => Some("failed".to_owned()),
            Self::Cancelled => Some("cancelled".to_owned()),
            Self::Unfinished(call) => Some(format!("unfinished: {call}")),
            Self::Saved => None,
            Self::Hidden => Some("attention hidden".to_owned()),
        }
    }

    /// The attention marker's identity, or `None` when there is nothing to
    /// dismiss. The key survives a rail refresh so a dismissal sticks until a
    /// different request arrives.
    #[must_use]
    pub fn attention_key(&self) -> Option<String> {
        match self {
            Self::Waiting(command) => Some(format!("input:{command}")),
            Self::Unfinished(call) => Some(format!("unfinished:{call}")),
            _ => None,
        }
    }
}

/// One session in the rail, cached when the workspace opens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RailEntry {
    /// The session id a later phase can resume.
    pub id: String,
    /// The title or first prompt, shortened for the rail.
    pub title: String,
    /// Where the session is rooted.
    pub cwd: String,
    /// What is known about its current state.
    pub state: RailState,
}

/// The workspace layout's state.
///
/// Nothing in here touches the composer: a resize or a stream only changes
/// which panes are drawn and which row is selected, never what is being typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceState {
    /// Whether the workspace layout is showing at all.
    pub open: bool,
    /// The band the last draw measured.
    pub band: Band,
    /// The pane the inspection actions address.
    pub focus: Pane,
    /// Whether the inspector shows a transcript row or the change view.
    pub inspector: Inspector,
    /// Which change set the change view collects.
    pub scope: Scope,
    /// The all-files entry the person expanded into its hunks, if any.
    pub expanded: Option<String>,
    /// The file under the change cursor.
    pub file: usize,
    /// The hunk under the change cursor.
    pub hunk: usize,
    /// The change view's first visible line.
    pub scroll: usize,
    /// The hunk a review comment is anchored to, once pinned.
    pub anchor: Option<Anchor>,
    /// The check under the checks-pane cursor.
    pub check_selected: usize,
    /// The checks detail's first visible line.
    pub checks_scroll: usize,
    /// The background process under the processes-pane cursor.
    pub process_selected: usize,
    /// The process detail's first visible line.
    pub processes_scroll: usize,
    /// Whether the person folded the rail away.
    pub rail_collapsed: bool,
    /// Whether the inspector owns the whole body.
    pub maximized: bool,
    /// Whether the inspector is showing (always true in the wide band).
    pub inspector_open: bool,
    /// The transcript row under the conversation cursor.
    pub selected: Option<usize>,
    /// The row the inspector stays on while new output arrives.
    pub pinned: Option<usize>,
    /// Sessions the rail lists, cached when the workspace opens.
    pub rail: Vec<RailEntry>,
    /// The rail row under its cursor.
    pub rail_selected: usize,
    /// The file the file inspector shows, read when it opened.
    pub file_view: Option<crate::file_view::FileView>,
}

impl Default for WorkspaceState {
    fn default() -> Self {
        Self {
            open: false,
            band: Band::Medium,
            focus: Pane::Conversation,
            inspector: Inspector::Row,
            scope: Scope::ThisTurn,
            expanded: None,
            file: 0,
            hunk: 0,
            scroll: 0,
            anchor: None,
            check_selected: 0,
            checks_scroll: 0,
            process_selected: 0,
            processes_scroll: 0,
            rail_collapsed: false,
            maximized: false,
            inspector_open: false,
            selected: None,
            pinned: None,
            rail: Vec::new(),
            rail_selected: 0,
            file_view: None,
        }
    }
}

impl WorkspaceState {
    /// Open on the conversation, keeping whatever was selected last time.
    pub fn open(&mut self, rows: usize) {
        self.open = true;
        self.focus = Pane::Conversation;
        self.maximized = false;
        self.inspector = Inspector::Row;
        if self.selected.is_none() {
            self.selected = rows.checked_sub(1);
        }
        self.clamp(rows);
    }

    /// Fold the layout away; the next open starts from the conversation.
    pub fn close(&mut self) {
        self.open = false;
        self.maximized = false;
        self.inspector_open = false;
        self.focus = Pane::Conversation;
    }

    /// Keep the cursors inside a transcript that has just shrunk.
    ///
    /// Rows are only appended while a session runs, so a cursor into an older
    /// row stays on that row; a fold, a clear or a resume can remove the end,
    /// and a cursor past the new end moves to the newest row left.
    pub fn clamp(&mut self, rows: usize) {
        if rows == 0 {
            self.selected = None;
            self.pinned = None;
            return;
        }
        if self.selected.is_some_and(|index| index >= rows) {
            self.selected = Some(rows - 1);
        }
        if self.pinned.is_some_and(|index| index >= rows) {
            self.pinned = Some(rows - 1);
        }
    }

    /// Move the conversation cursor by `delta` rows, clamped to the transcript.
    pub fn move_selection(&mut self, delta: isize, rows: usize) {
        if rows == 0 {
            self.selected = None;
            return;
        }
        let current = self.selected.unwrap_or(rows - 1);
        let next = current.saturating_add_signed(delta).min(rows - 1);
        self.selected = Some(next);
    }

    /// Move the rail cursor by `delta` entries.
    pub fn move_rail(&mut self, delta: isize) {
        if self.rail.is_empty() {
            self.rail_selected = 0;
            return;
        }
        let last = self.rail.len() - 1;
        self.rail_selected = self.rail_selected.saturating_add_signed(delta).min(last);
    }

    /// Move focus to the next pane this band can show.
    pub fn cycle_focus(&mut self) {
        self.focus = match self.focus {
            Pane::Rail => Pane::Conversation,
            Pane::Conversation => Pane::Inspector,
            Pane::Inspector => {
                if self.band.has_rail() && !self.rail_collapsed {
                    Pane::Rail
                } else {
                    Pane::Conversation
                }
            }
        };
    }

    /// The row the inspector shows: the pinned one wins over the cursor.
    #[must_use]
    pub fn inspected(&self) -> Option<usize> {
        self.pinned.or(self.selected)
    }

    /// Show the change view for `scope`, keeping the pane's focus.
    ///
    /// Switching scope starts at the first hunk; collecting the same scope
    /// again keeps the cursor where the person left it.
    pub fn show_changes(&mut self, scope: Scope) {
        if self.inspector != Inspector::Changes || self.scope != scope {
            self.file = 0;
            self.hunk = 0;
            self.scroll = 0;
            self.expanded = None;
        }
        self.inspector = Inspector::Changes;
        self.scope = scope;
        self.inspector_open = true;
        self.focus = Pane::Inspector;
    }

    /// Show the checks pane, keeping whatever pane state the person left.
    pub fn show_checks(&mut self) {
        self.inspector = Inspector::Checks;
        self.inspector_open = true;
        self.focus = Pane::Inspector;
        self.checks_scroll = 0;
    }

    /// Show `view` in the file inspector.
    pub fn show_file(&mut self, view: crate::file_view::FileView) {
        self.file_view = Some(view);
        self.inspector = Inspector::File;
        self.inspector_open = true;
        self.focus = Pane::Inspector;
    }

    /// Show the background-processes pane.
    pub fn show_processes(&mut self) {
        self.inspector = Inspector::Processes;
        self.inspector_open = true;
        self.focus = Pane::Inspector;
        self.processes_scroll = 0;
    }

    /// Move the checks cursor by `delta` entries.
    pub fn move_check(&mut self, delta: isize, len: usize) {
        self.check_selected = stepped(self.check_selected, delta, len);
        self.checks_scroll = 0;
    }

    /// Move the processes cursor by `delta` entries.
    pub fn move_process(&mut self, delta: isize, len: usize) {
        self.process_selected = stepped(self.process_selected, delta, len);
        self.processes_scroll = 0;
    }

    /// Scroll the check detail by `delta` lines, bounded by `total`.
    pub fn scroll_check(&mut self, delta: isize, total: usize) {
        self.checks_scroll = stepped(self.checks_scroll, delta, total);
    }

    /// Scroll the process detail by `delta` lines, bounded by `total`.
    pub fn scroll_process(&mut self, delta: isize, total: usize) {
        self.processes_scroll = stepped(self.processes_scroll, delta, total);
    }

    /// Keep the change cursor inside a view that has just been replaced.
    ///
    /// An expanded all-files entry wins over the old index: its path is what
    /// the person chose, and the list order may have changed under it.
    pub fn refresh_changes(&mut self, changes: &ChangeSet) {
        if let Some(path) = &self.expanded
            && let Some(index) = changes.entries.iter().position(|entry| &entry.path == path)
        {
            self.file = index;
        }
        if changes.entries.is_empty() {
            self.file = 0;
            self.hunk = 0;
            return;
        }
        self.file = self.file.min(changes.entries.len() - 1);
        let hunks = changes.entries[self.file].hunks.len();
        self.hunk = if hunks == 0 {
            0
        } else {
            self.hunk.min(hunks - 1)
        };
    }

    /// Move the change cursor by `delta` hunks, skipping files with no hunks.
    pub fn move_change(&mut self, delta: isize, changes: &ChangeSet) {
        let slots: Vec<(usize, usize)> = changes
            .entries
            .iter()
            .enumerate()
            .flat_map(|(file, entry)| (0..entry.hunks.len()).map(move |hunk| (file, hunk)))
            .collect();
        let Some(last) = slots.len().checked_sub(1) else {
            self.file = 0;
            self.hunk = 0;
            return;
        };
        let current = slots
            .iter()
            .position(|&(file, hunk)| file == self.file && hunk == self.hunk)
            .unwrap_or(0);
        let next = (current as isize)
            .saturating_add(delta)
            .clamp(0, last as isize) as usize;
        (self.file, self.hunk) = slots[next];
        self.scroll = 0;
    }

    /// Move the all-files cursor by `delta` entries, starting at the first hunk.
    pub fn move_file(&mut self, delta: isize, changes: &ChangeSet) {
        let Some(last) = changes.entries.len().checked_sub(1) else {
            self.file = 0;
            self.hunk = 0;
            return;
        };
        self.file = (self.file as isize)
            .saturating_add(delta)
            .clamp(0, last as isize) as usize;
        self.hunk = 0;
        self.scroll = 0;
    }

    /// Move the all-files cursor, walking an expanded file's hunks first.
    ///
    /// The list stays navigable in both directions: down through the hunks of
    /// an expanded file reaches the next file, and up from its first hunk
    /// reaches the previous one.
    pub fn move_all(&mut self, delta: isize, changes: &ChangeSet) {
        let hunks = changes
            .entries
            .get(self.file)
            .map_or(0, |entry| entry.hunks.len());
        let within = if delta > 0 {
            (self.hunk + 1) < hunks
        } else {
            delta < 0 && self.hunk > 0
        };
        if within {
            self.hunk = self.hunk.saturating_add_signed(delta);
            self.scroll = 0;
        } else {
            self.move_file(delta, changes);
        }
    }

    /// The hunk under the change cursor.
    #[must_use]
    pub fn selected_change<'a>(
        &self,
        changes: &'a ChangeSet,
    ) -> Option<(&'a ChangeEntry, &'a ChangeHunk)> {
        let entry = changes.entries.get(self.file)?;
        let hunk = entry.hunks.get(self.hunk)?;
        Some((entry, hunk))
    }

    /// Anchor the selected hunk, so later edits cannot move the comment.
    pub fn pin_hunk(&mut self, changes: &ChangeSet) -> Option<Anchor> {
        let anchor = self.selected_change(changes)?.0.anchor(self.hunk)?;
        self.anchor = Some(anchor.clone());
        Some(anchor)
    }

    /// Scroll the change view by `delta` lines, bounded by `total`.
    pub fn scroll_changes(&mut self, delta: isize, total: usize) {
        let max = total.saturating_sub(1);
        self.scroll = (self.scroll as isize)
            .saturating_add(delta)
            .clamp(0, max as isize) as usize;
    }

    /// How the pinned hunk relates to the view on screen.
    ///
    /// A hunk whose text moved is `Moved`, never silently retargeted: the
    /// caller offers the new range and keeps the old one visible. A file that
    /// left the view is `Gone`, which is not the same as a changed hunk.
    #[must_use]
    pub fn anchor_state(&self, changes: &ChangeSet) -> AnchorState {
        let Some(anchor) = &self.anchor else {
            return AnchorState::None;
        };
        match changes.hunk_at(anchor) {
            Some((entry, change)) => {
                let current = Anchor::of(&entry.path, &change.hunk);
                if current.new_start == anchor.new_start && current.new_end == anchor.new_end {
                    AnchorState::Fresh(anchor.clone())
                } else {
                    AnchorState::Moved(current)
                }
            }
            None if changes.entry(&anchor.path).is_some() => AnchorState::Stale,
            None => AnchorState::Gone,
        }
    }

    /// Close one layer, returning true when this was the layer Back addressed.
    ///
    /// The order matches what a person sees: a maximized inspector gives the
    /// body back, a focused inspector closes, and any other focused pane
    /// returns to the conversation. When nothing is open the caller falls
    /// through to the composer's own Escape behaviour.
    pub fn back(&mut self) -> bool {
        if self.maximized {
            self.maximized = false;
            self.focus = Pane::Inspector;
            return true;
        }
        if self.inspector_open && self.band == Band::Narrow {
            self.inspector_open = false;
            self.focus = Pane::Conversation;
            return true;
        }
        if self.focus == Pane::Inspector {
            self.inspector_open = false;
            self.focus = Pane::Conversation;
            return true;
        }
        if self.focus != Pane::Conversation {
            self.focus = Pane::Conversation;
            return true;
        }
        false
    }
}

/// `index` moved by `delta` inside `0..len`; an empty pane stays at zero.
fn stepped(index: usize, delta: isize, len: usize) -> usize {
    let Some(last) = len.checked_sub(1) else {
        return 0;
    };
    (index.min(last) as isize)
        .saturating_add(delta)
        .clamp(0, last as isize) as usize
}

/// The words a row's kind is drawn with.
#[must_use]
pub fn kind_label(kind: RowKind) -> &'static str {
    match kind {
        RowKind::User => "you",
        RowKind::Assistant => "answer",
        RowKind::ToolCall => "tool call",
        RowKind::ToolResult => "tool result",
        RowKind::Error => "error",
        RowKind::Notice => "notice",
        RowKind::Diff => "diff",
        RowKind::Summary => "turn summary",
        RowKind::SummaryFailed => "failed turn",
    }
}

/// One line naming a transcript row for the inspector and the palette.
#[must_use]
pub fn row_label(index: usize, row: &Row) -> String {
    row_label_with(index, row, " · ")
}

/// [`row_label`] with the separator the screen draws with, so ASCII mode keeps
/// the whole title inside the terminal's glyph set.
#[must_use]
pub fn row_label_with(index: usize, row: &Row, separator: &str) -> String {
    match &row.title {
        Some(title) => format!("row {index}{separator}{} {title}", kind_label(row.kind)),
        None => format!("row {index}{separator}{}", kind_label(row.kind)),
    }
}

/// The text the inspector shows for one row, already bounded for a pane.
#[must_use]
pub fn row_lines(row: &Row) -> Vec<String> {
    if row.kind == RowKind::Diff {
        let mut lines = Vec::new();
        for line in row.rendered.iter().flatten().take(200) {
            let text: String = line.spans.iter().map(|span| span.text.as_str()).collect();
            lines.push(text);
        }
        return lines;
    }
    let mut lines: Vec<String> = row.text.lines().take(200).map(str::to_owned).collect();
    if row.text.lines().count() > 200 {
        lines.push("... (the row is longer than the inspector shows)".to_owned());
    }
    lines
}

/// What the attach action puts in the draft.
///
/// It is a reference, not the row's bytes: the draft says which evidence the
/// person means, and a later phase replaces this with a line-specific hunk.
#[must_use]
pub fn attachment_reference(index: usize, row: &Row) -> String {
    let first = row.text.lines().next().unwrap_or_default();
    let excerpt: String = first.chars().take(160).collect();
    if excerpt.is_empty() {
        format!("[{}]\n", row_label(index, row))
    } else {
        format!("[{}]\n{excerpt}\n", row_label(index, row))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::{ChangeEntry, ChangeHunk, Owner};
    use niki_render::{DiffKind, DiffLine, Hunk};

    fn hunk(old_start: u32, new_start: u32, text: &str) -> Hunk {
        Hunk {
            old_start,
            new_start,
            lines: vec![DiffLine {
                kind: DiffKind::Add,
                old_no: None,
                new_no: Some(new_start),
                text: text.to_owned(),
            }],
        }
    }

    fn changes(scope: Scope, files: &[(&str, Vec<Hunk>)]) -> ChangeSet {
        ChangeSet {
            scope,
            entries: files
                .iter()
                .map(|(path, hunks)| ChangeEntry {
                    path: (*path).to_owned(),
                    owner: Owner::Agent,
                    note: None,
                    hunks: hunks
                        .iter()
                        .cloned()
                        .map(|hunk| ChangeHunk {
                            hunk,
                            owner: Owner::Agent,
                        })
                        .collect(),
                    fingerprint: "f".to_owned(),
                    additions: hunks.len(),
                    deletions: 0,
                })
                .collect(),
            withheld: None,
        }
    }

    fn row(kind: RowKind, title: Option<&str>, text: &str) -> Row {
        Row {
            kind,
            title: title.map(str::to_owned),
            text: text.to_owned(),
            rendered: None,
        }
    }

    #[test]
    fn the_bands_split_at_the_documented_widths() {
        assert_eq!(Band::of(60), Band::Narrow);
        assert_eq!(Band::of(99), Band::Narrow);
        assert_eq!(Band::of(100), Band::Medium);
        assert_eq!(Band::of(143), Band::Medium);
        assert_eq!(Band::of(144), Band::Wide);
        assert!(Band::Wide.has_rail());
        assert!(!Band::Medium.has_rail());
        assert!(!Band::Narrow.has_side_pane());
    }

    #[test]
    fn opening_puts_the_cursor_on_the_newest_row_and_closing_folds_it() {
        let mut workspace = WorkspaceState::default();
        assert!(!workspace.open);
        workspace.open(3);
        assert!(workspace.open);
        assert_eq!(workspace.selected, Some(2));
        assert_eq!(workspace.focus, Pane::Conversation);
        workspace.inspector_open = true;
        workspace.maximized = true;
        workspace.close();
        assert!(!workspace.open);
        assert!(!workspace.maximized);
        assert!(!workspace.inspector_open);
    }

    #[test]
    fn the_cursor_stops_at_the_edges_and_follows_a_fold() {
        let mut workspace = WorkspaceState::default();
        workspace.open(3);
        workspace.move_selection(5, 3);
        assert_eq!(workspace.selected, Some(2));
        workspace.move_selection(-9, 3);
        assert_eq!(workspace.selected, Some(0));
        workspace.selected = Some(1);
        workspace.pinned = Some(2);
        workspace.clamp(2);
        assert_eq!(workspace.selected, Some(1));
        assert_eq!(workspace.pinned, Some(1));
        workspace.clamp(0);
        assert_eq!(workspace.selected, None);
        assert_eq!(workspace.pinned, None);
    }

    #[test]
    fn focus_cycles_through_the_panes_the_band_can_show() {
        let mut workspace = WorkspaceState {
            band: Band::Wide,
            ..WorkspaceState::default()
        };
        assert_eq!(workspace.focus, Pane::Conversation);
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Inspector);
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Rail);
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Conversation);

        workspace.band = Band::Narrow;
        workspace.focus = Pane::Inspector;
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Conversation);
    }

    #[test]
    fn back_closes_the_top_layer_only() {
        let mut workspace = WorkspaceState::default();
        assert!(!workspace.back(), "classic mode is the composer's");

        workspace.open(2);
        workspace.inspector_open = true;
        workspace.focus = Pane::Inspector;
        workspace.maximized = true;
        assert!(workspace.back());
        assert!(!workspace.maximized);
        assert_eq!(workspace.focus, Pane::Inspector);

        workspace.focus = Pane::Inspector;
        workspace.band = Band::Wide;
        assert!(workspace.back());
        assert!(!workspace.inspector_open);
        assert_eq!(workspace.focus, Pane::Conversation);

        workspace.focus = Pane::Rail;
        assert!(workspace.back());
        assert_eq!(workspace.focus, Pane::Conversation);
    }

    #[test]
    fn a_narrow_inspector_closes_with_one_back() {
        let mut workspace = WorkspaceState::default();
        workspace.open(1);
        workspace.band = Band::Narrow;
        workspace.inspector_open = true;
        workspace.focus = Pane::Inspector;
        assert!(workspace.back());
        assert!(!workspace.inspector_open);
        assert_eq!(workspace.focus, Pane::Conversation);
    }

    #[test]
    fn the_rail_cursor_stops_at_its_edges() {
        let mut workspace = WorkspaceState::default();
        workspace.move_rail(4);
        assert_eq!(workspace.rail_selected, 0, "an empty rail has one row");
        workspace.rail = vec![
            RailEntry {
                id: "a".to_owned(),
                title: "first".to_owned(),
                cwd: "/a".to_owned(),
                state: RailState::Saved,
            },
            RailEntry {
                id: "b".to_owned(),
                title: "second".to_owned(),
                cwd: "/b".to_owned(),
                state: RailState::Working,
            },
        ];
        workspace.move_rail(9);
        assert_eq!(workspace.rail_selected, 1);
        workspace.move_rail(-9);
        assert_eq!(workspace.rail_selected, 0);
    }

    #[test]
    fn the_inspector_labels_and_bounds_the_row_it_shows() {
        let result = row(RowKind::ToolResult, Some("shell"), "one\ntwo\nthree");
        assert_eq!(row_label(4, &result), "row 4 · tool result shell");
        assert_eq!(row_lines(&result), ["one", "two", "three"]);
        let reference = attachment_reference(4, &result);
        assert!(
            reference.starts_with("[row 4 · tool result shell]\none\n"),
            "{reference}"
        );
        let long = row(RowKind::Assistant, None, &"x".repeat(400));
        assert_eq!(
            attachment_reference(0, &long).lines().nth(1).map(str::len),
            Some(160)
        );
    }

    #[test]
    fn the_checks_and_processes_panes_keep_their_own_cursors() {
        let mut workspace = WorkspaceState::default();
        workspace.open(0);
        workspace.show_checks();
        assert_eq!(workspace.inspector, Inspector::Checks);
        assert!(workspace.inspector_open);
        assert_eq!(workspace.focus, Pane::Inspector);
        workspace.move_check(1, 3);
        workspace.move_check(9, 3);
        assert_eq!(workspace.check_selected, 2);
        workspace.show_processes();
        assert_eq!(workspace.process_selected, 0);
        workspace.move_process(1, 2);
        assert_eq!(workspace.process_selected, 1);
        workspace.move_process(1, 2);
        assert_eq!(workspace.process_selected, 1);
        workspace.scroll_check(4, 10);
        assert_eq!(workspace.checks_scroll, 4);
        workspace.move_check(1, 3);
        assert_eq!(workspace.checks_scroll, 0);
        workspace.move_check(1, 0);
        assert_eq!(workspace.check_selected, 0);
    }

    #[test]
    fn the_change_cursor_walks_hunks_and_skips_files_without_one() {
        let view = changes(
            Scope::ThisTurn,
            &[
                ("a.rs", vec![hunk(1, 1, "one"), hunk(9, 9, "two")]),
                ("empty.rs", Vec::new()),
                ("c.rs", vec![hunk(3, 3, "three")]),
            ],
        );
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::ThisTurn);
        assert_eq!(workspace.focus, Pane::Inspector);
        assert!(workspace.inspector_open);
        assert_eq!((workspace.file, workspace.hunk), (0, 0));
        workspace.move_change(1, &view);
        assert_eq!((workspace.file, workspace.hunk), (0, 1));
        workspace.move_change(1, &view);
        assert_eq!((workspace.file, workspace.hunk), (2, 0));
        workspace.move_change(9, &view);
        assert_eq!((workspace.file, workspace.hunk), (2, 0));
        workspace.move_change(-9, &view);
        assert_eq!((workspace.file, workspace.hunk), (0, 0));
    }

    #[test]
    fn switching_scope_restarts_the_cursor_but_reopening_keeps_it() {
        let view = changes(
            Scope::WorkingTree,
            &[("a.rs", vec![hunk(1, 1, "one"), hunk(9, 9, "two")])],
        );
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::ThisTurn);
        workspace.move_change(1, &view);
        workspace.show_changes(Scope::ThisTurn);
        assert_eq!(workspace.hunk, 1, "the same scope keeps the cursor");
        workspace.show_changes(Scope::WorkingTree);
        assert_eq!(workspace.hunk, 0, "a new scope starts at the first hunk");
    }

    #[test]
    fn a_pinned_hunk_reports_fresh_moved_stale_and_gone() {
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::ThisTurn);
        let view = changes(Scope::ThisTurn, &[("a.rs", vec![hunk(1, 1, "one")])]);
        assert_eq!(workspace.anchor_state(&view), AnchorState::None);
        let anchor = workspace.pin_hunk(&view).expect("a hunk to pin");
        assert_eq!(
            workspace.anchor_state(&view),
            AnchorState::Fresh(anchor.clone())
        );

        let moved = changes(Scope::ThisTurn, &[("a.rs", vec![hunk(30, 40, "one")])]);
        match workspace.anchor_state(&moved) {
            AnchorState::Moved(current) => {
                assert_eq!(current.new_start, 40);
                assert_ne!(current.new_start, anchor.new_start);
            }
            other => panic!("expected a moved hunk, got {other:?}"),
        }

        let stale = changes(Scope::ThisTurn, &[("a.rs", vec![hunk(1, 1, "different")])]);
        assert_eq!(workspace.anchor_state(&stale), AnchorState::Stale);

        let gone = changes(Scope::ThisTurn, &[("b.rs", vec![hunk(1, 1, "one")])]);
        assert_eq!(workspace.anchor_state(&gone), AnchorState::Gone);
    }

    #[test]
    fn pinning_needs_a_hunk_to_pin() {
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::ThisTurn);
        let empty = changes(Scope::ThisTurn, &[("a.rs", Vec::new())]);
        assert_eq!(workspace.pin_hunk(&empty), None);
        assert!(workspace.anchor.is_none());
    }

    #[test]
    fn refresh_clamps_the_cursor_inside_a_shrunk_view() {
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::ThisTurn);
        workspace.file = 3;
        workspace.hunk = 4;
        let small = changes(Scope::ThisTurn, &[("a.rs", vec![hunk(1, 1, "one")])]);
        workspace.refresh_changes(&small);
        assert_eq!((workspace.file, workspace.hunk), (0, 0));
        workspace.refresh_changes(&changes(Scope::ThisTurn, &[]));
        assert_eq!((workspace.file, workspace.hunk), (0, 0));
    }

    #[test]
    fn scrolling_stops_at_the_last_line() {
        let mut workspace = WorkspaceState::default();
        workspace.scroll_changes(5, 3);
        assert_eq!(workspace.scroll, 2);
        workspace.scroll_changes(-9, 3);
        assert_eq!(workspace.scroll, 0);
        workspace.scroll_changes(1, 0);
        assert_eq!(workspace.scroll, 0);
    }

    #[test]
    fn the_all_files_cursor_walks_an_expanded_files_hunks_then_moves_on() {
        let view = changes(
            Scope::AllFiles,
            &[
                ("empty.rs", Vec::new()),
                ("a.rs", vec![hunk(1, 1, "one"), hunk(9, 9, "two")]),
                ("b.rs", Vec::new()),
            ],
        );
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::AllFiles);
        workspace.file = 1;
        workspace.move_all(1, &view);
        assert_eq!((workspace.file, workspace.hunk), (1, 1));
        workspace.move_all(1, &view);
        assert_eq!(
            (workspace.file, workspace.hunk),
            (2, 0),
            "the last hunk moves on"
        );
        workspace.move_all(-1, &view);
        assert_eq!((workspace.file, workspace.hunk), (1, 0));
        workspace.move_all(-1, &view);
        assert_eq!(
            (workspace.file, workspace.hunk),
            (0, 0),
            "the first hunk moves back"
        );
    }

    #[test]
    fn an_expanded_path_keeps_the_cursor_when_the_list_order_changes() {
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::AllFiles);
        workspace.expanded = Some("b.rs".to_owned());
        let view = changes(
            Scope::AllFiles,
            &[("a.rs", Vec::new()), ("b.rs", Vec::new())],
        );
        workspace.file = 0;
        workspace.refresh_changes(&view);
        assert_eq!(workspace.file, 1, "the cursor stays on the expanded entry");
    }

    #[test]
    fn switching_scope_drops_the_expanded_entry() {
        let mut workspace = WorkspaceState::default();
        workspace.show_changes(Scope::AllFiles);
        workspace.expanded = Some("a.rs".to_owned());
        workspace.show_changes(Scope::AllFiles);
        assert!(workspace.expanded.is_some(), "the same scope keeps it");
        workspace.show_changes(Scope::ThisTurn);
        assert_eq!(workspace.expanded, None);
    }

    #[test]
    fn a_rail_state_says_only_what_the_evidence_shows() {
        assert_eq!(RailState::Saved.word(), None);
        assert_eq!(
            RailState::Waiting("cargo test".to_owned())
                .word()
                .as_deref(),
            Some("needs input: cargo test")
        );
        assert_eq!(
            RailState::Unfinished("call_7".to_owned())
                .attention_key()
                .as_deref(),
            Some("unfinished:call_7")
        );
        assert_eq!(RailState::Working.attention_key(), None);
        assert_eq!(
            RailState::Hidden.word().as_deref(),
            Some("attention hidden"),
            "a folded marker says so rather than pretending it is gone"
        );
    }
}
