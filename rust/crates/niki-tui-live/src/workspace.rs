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

use std::collections::BTreeSet;

use crate::change::{Anchor, ChangeEntry, ChangeHunk, ChangeSet, Scope};
use crate::transcript::{Row, RowKind};

mod layout;

pub use layout::{DockLayout, LayoutPrefs, SplitterKind};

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
    /// The bottom activity dock.
    Dock,
}

impl Pane {
    /// The name the footer and palette use.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rail => "sessions",
            Self::Conversation => "conversation",
            Self::Inspector => "inspector",
            Self::Dock => "activity",
        }
    }

    /// The stable name a saved view uses for this pane.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Rail => "rail",
            Self::Conversation => "conversation",
            Self::Inspector => "inspector",
            Self::Dock => "dock",
        }
    }

    /// The pane a saved view names, when it is one this build knows.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "rail" => Some(Self::Rail),
            "conversation" => Some(Self::Conversation),
            "inspector" => Some(Self::Inspector),
            "dock" => Some(Self::Dock),
            _ => None,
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
    /// The last page capture and screenshot, described without image output.
    Preview,
    /// The review summary over the collected changes and checks.
    Review,
}

impl Inspector {
    /// The tab-strip label for this view.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Row => "Evidence",
            Self::Changes => "Changes",
            Self::Checks => "Checks",
            Self::Processes => "Processes",
            Self::File => "File",
            Self::Preview => "Preview",
            Self::Review => "Review",
        }
    }
}

/// Most inspector tabs one session keeps, the fixed views included.
pub const MAX_INSPECTOR_TABS: usize = 24;

/// One tab in the inspector's tab strip.
///
/// The fixed views are singletons whose state already lives in
/// [`WorkspaceState`]; a file tab adds one document to that list. The active
/// tab and [`Inspector`] always agree: switching tabs is how the active view
/// changes, and the `show_*` methods are the tab activations the keys use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InspectorTab {
    /// The selected transcript row's evidence.
    Row,
    /// The change view.
    Changes,
    /// The checks view.
    Checks,
    /// The background processes a turn started.
    Processes,
    /// The page capture view, present once a capture exists.
    Preview,
    /// The review summary over the collected changes and checks.
    Review,
    /// One open document, identified by the path the tab shows.
    File {
        /// The path as the file view displays it.
        path: String,
    },
}

impl InspectorTab {
    /// The five views every session starts with, in strip order.
    #[must_use]
    pub fn fixed() -> [Self; 5] {
        [
            Self::Row,
            Self::Changes,
            Self::Checks,
            Self::Processes,
            Self::Review,
        ]
    }

    /// The fixed view this tab shows, when it is not a document.
    #[must_use]
    pub fn inspector(&self) -> Inspector {
        match self {
            Self::Row => Inspector::Row,
            Self::Changes => Inspector::Changes,
            Self::Checks => Inspector::Checks,
            Self::Processes => Inspector::Processes,
            Self::Preview => Inspector::Preview,
            Self::Review => Inspector::Review,
            Self::File { .. } => Inspector::File,
        }
    }

    /// The tab's label: the file's last path component for a document.
    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::File { path } => path
                .rsplit('/')
                .next()
                .filter(|name| !name.is_empty())
                .unwrap_or(path.as_str())
                .to_owned(),
            tab => tab.inspector().label().to_owned(),
        }
    }

    /// The stable text a saved view uses for this tab.
    #[must_use]
    pub fn descriptor(&self) -> String {
        match self {
            Self::Row => "row".to_owned(),
            Self::Changes => "changes".to_owned(),
            Self::Checks => "checks".to_owned(),
            Self::Processes => "processes".to_owned(),
            Self::Preview => "preview".to_owned(),
            Self::Review => "review".to_owned(),
            Self::File { path } => format!("file:{path}"),
        }
    }

    /// The tab a saved view names, when it is one this build knows.
    #[must_use]
    pub fn from_descriptor(text: &str) -> Option<Self> {
        match text {
            "row" => Some(Self::Row),
            "changes" => Some(Self::Changes),
            "checks" => Some(Self::Checks),
            "processes" => Some(Self::Processes),
            "preview" => Some(Self::Preview),
            "review" => Some(Self::Review),
            _ => text
                .strip_prefix("file:")
                .filter(|path| !path.is_empty())
                .map(|path| Self::File {
                    path: path.to_owned(),
                }),
        }
    }

    /// Whether this tab is a document that can be closed.
    #[must_use]
    pub fn is_file(&self) -> bool {
        matches!(self, Self::File { .. })
    }
}

/// The view selected in the bottom activity dock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockTab {
    /// Shell outcomes with their recorded exit.
    Checks,
    /// Background processes with bounded live tails.
    Processes,
    /// Tool and approval lifecycle, oldest first.
    Timeline,
}

impl DockTab {
    /// The short label the tab strip draws.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Checks => "Checks",
            Self::Processes => "Processes",
            Self::Timeline => "Activity",
        }
    }

    /// The next tab, wrapping at the end.
    #[must_use]
    pub fn next(self) -> Self {
        match self {
            Self::Checks => Self::Processes,
            Self::Processes => Self::Timeline,
            Self::Timeline => Self::Checks,
        }
    }

    /// The previous tab, wrapping at the start.
    #[must_use]
    pub fn previous(self) -> Self {
        match self {
            Self::Checks => Self::Timeline,
            Self::Processes => Self::Checks,
            Self::Timeline => Self::Processes,
        }
    }

    /// The stable name a saved view uses for this tab.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Checks => "checks",
            Self::Processes => "processes",
            Self::Timeline => "timeline",
        }
    }

    /// The tab a saved view names, when it is one this build knows.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "checks" => Some(Self::Checks),
            "processes" => Some(Self::Processes),
            "timeline" => Some(Self::Timeline),
            _ => None,
        }
    }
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

/// What the rail lists: saved sessions, or the workspace's indexed files.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RailMode {
    /// Saved sessions and their proven state.
    #[default]
    Sessions,
    /// Indexed workspace files; Enter opens the selected one.
    Files,
}

impl RailMode {
    /// The stable name a saved view uses for this mode.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Sessions => "sessions",
            Self::Files => "files",
        }
    }

    /// The mode a saved view names, when it is one this build knows.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            "sessions" => Some(Self::Sessions),
            "files" => Some(Self::Files),
            _ => None,
        }
    }
}

/// One displayed rail row: a session group header, a session, or a file-tree
/// node. The renderer and the click mapping both walk these rows, so what is
/// drawn is exactly what a press lands on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RailRow {
    /// A session root heading, emitted when the root changes.
    Header(String),
    /// A session by index into [`WorkspaceState::rail`].
    Session(usize),
    /// A file-tree directory at `depth`.
    Dir {
        /// Root-relative directory path.
        path: String,
        /// Indentation depth (root children are 0).
        depth: usize,
    },
    /// A file-tree file at `depth`.
    File {
        /// Root-relative file path.
        path: String,
        /// Indentation depth (root children are 0).
        depth: usize,
    },
}

impl RailRow {
    /// The path this row selects in Files mode, when it is a tree node.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Dir { path, .. } | Self::File { path, .. } => Some(path),
            Self::Header(_) | Self::Session(_) => None,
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
    /// Preferred rail width. A narrow body clamps the drawn value without
    /// changing this one, so widening restores it.
    pub rail_width: u16,
    /// Preferred inspector share of the body width, in percent.
    pub inspector_percent: u16,
    /// Preferred activity-dock height.
    pub dock_height: u16,
    /// Whether the bottom activity dock is showing.
    pub dock_open: bool,
    /// The dock's selected tab.
    pub dock_tab: DockTab,
    /// Optional maximum conversation width, centred within its slot.
    pub max_conversation_width: Option<u16>,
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
    /// What the rail currently lists.
    pub rail_mode: RailMode,
    /// The rail filter text; empty lists everything.
    pub rail_filter: String,
    /// Indexed workspace files for Files mode, relative and sorted.
    pub rail_files: Vec<String>,
    /// File-tree directories the person expanded in Files mode.
    pub rail_expanded_dirs: BTreeSet<String>,
    /// The file-tree row under the Files-mode cursor (a dir or file path).
    pub rail_cursor_path: Option<String>,
    /// The file the file inspector shows, read when it opened.
    pub file_view: Option<crate::file_view::FileView>,
    /// The inspector's tabs in strip order.
    pub tabs: Vec<InspectorTab>,
    /// The tab the inspector shows.
    pub active_tab: usize,
    /// Every open document's stored view, parallel to the file tabs.
    ///
    /// The active document is copied out to `file_view` while it shows, so
    /// switching tabs preserves each document's scroll and search without
    /// keeping two live copies of the same lines.
    pub file_tabs: Vec<crate::file_view::FileView>,
    /// Documents closed most recently last, for reopening.
    pub closed_file_tabs: Vec<crate::file_view::FileView>,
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
            rail_width: layout::DEFAULT_RAIL,
            inspector_percent: layout::DEFAULT_INSPECTOR_PERCENT,
            dock_height: layout::DEFAULT_DOCK_HEIGHT,
            dock_open: false,
            dock_tab: DockTab::Checks,
            max_conversation_width: None,
            maximized: false,
            inspector_open: false,
            selected: None,
            pinned: None,
            rail: Vec::new(),
            rail_selected: 0,
            rail_mode: RailMode::Sessions,
            rail_filter: String::new(),
            rail_files: Vec::new(),
            rail_expanded_dirs: BTreeSet::new(),
            rail_cursor_path: None,
            file_view: None,
            tabs: InspectorTab::fixed().to_vec(),
            active_tab: 0,
            file_tabs: Vec::new(),
            closed_file_tabs: Vec::new(),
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
        if let Some(index) = self.tab_index_for(Inspector::Row) {
            self.active_tab = index;
        }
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

    /// The preferences the layout solver reads for this frame.
    ///
    /// Visibility comes from the existing fields so classic mode, the rail
    /// fold and the inspector's own Back behaviour keep their meaning. The
    /// widths are the persisted preferences, not last frame's clamped result.
    #[must_use]
    pub fn layout_prefs(&self) -> LayoutPrefs {
        LayoutPrefs {
            rail_width: self.rail_width,
            inspector_percent: self.inspector_percent,
            dock_height: self.dock_height,
            rail_visible: !self.rail_collapsed,
            inspector_visible: self.inspector_open,
            dock_visible: self.dock_open,
            max_conversation_width: self.max_conversation_width,
        }
    }

    /// Solve the body once for the renderer and the hit map.
    ///
    /// A wide or medium body keeps the inspector beside the conversation, as
    /// the workspace always has; only the narrow band needs `inspector_open`
    /// before it spends its single reading region on the inspector.
    #[must_use]
    pub fn solve_layout(&self, body: ratatui::layout::Rect) -> DockLayout {
        let band = Band::of(body.width);
        let mut prefs = self.layout_prefs();
        prefs.inspector_visible |= band.has_side_pane();
        layout::solve(body, prefs, self.focus)
    }

    /// Set the preferred rail width, keeping it inside the solver's range.
    pub fn resize_rail(&mut self, width: u16) {
        self.rail_width = width.clamp(layout::MIN_RAIL, layout::MAX_RAIL);
    }

    /// Update the preferred inspector share from a pointer column.
    ///
    /// The column is in the same coordinate space as the body, so a drag never
    /// depends on which border the renderer happened to draw. The inspector
    /// owns the cells to the right of the boundary, so its share is measured
    /// from the column to the body's right edge: grabbing the boundary where
    /// it already sits leaves the preference unchanged.
    pub fn resize_inspector_at(&mut self, body: ratatui::layout::Rect, column: u16) {
        if body.width == 0 {
            return;
        }
        let right = body.x.saturating_add(body.width);
        let inspector = right.saturating_sub(column).min(body.width);
        let percent = u32::from(inspector) * 100 / u32::from(body.width);
        self.inspector_percent = u16::try_from(percent)
            .unwrap_or(layout::DEFAULT_INSPECTOR_PERCENT)
            .clamp(20, 60);
    }

    /// Set the preferred inspector share, keeping it inside the solver's range.
    pub fn resize_inspector_percent(&mut self, percent: u16) {
        self.inspector_percent = percent.clamp(20, 60);
    }

    /// Set the preferred activity-dock height, keeping it in range.
    pub fn resize_dock(&mut self, height: u16) {
        self.dock_height = height.clamp(layout::MIN_DOCK_HEIGHT, 40);
    }

    /// Update the preferred dock height from a pointer row.
    ///
    /// The dock owns the rows below the boundary, so its height is measured
    /// from the row to the body's bottom edge.
    pub fn resize_dock_at(&mut self, body: ratatui::layout::Rect, row: u16) {
        let bottom = body.y.saturating_add(body.height);
        self.resize_dock(bottom.saturating_sub(row));
    }

    /// Move one boundary to a pointer cell inside `body`.
    ///
    /// Coordinates outside the body saturate through the preferred-size
    /// clamps, so a drag that leaves the window still ends at a usable size
    /// rather than wrapping or panicking.
    pub fn resize_at(
        &mut self,
        kind: SplitterKind,
        body: ratatui::layout::Rect,
        column: u16,
        row: u16,
    ) {
        match kind {
            SplitterKind::Rail => {
                self.resize_rail(column.saturating_sub(body.x).saturating_add(1));
            }
            SplitterKind::Inspector => self.resize_inspector_at(body, column),
            SplitterKind::Dock => self.resize_dock_at(body, row),
        }
    }

    /// Move the rail boundary by `delta` cells, to the right when positive.
    pub fn adjust_rail(&mut self, delta: isize) {
        self.resize_rail(shifted(self.rail_width, delta));
    }

    /// Move the inspector boundary by `delta` percentage points.
    ///
    /// Positive moves the boundary left, widening the inspector; that is the
    /// direction a left-arrow press moves it in keyboard resize mode.
    pub fn adjust_inspector_percent(&mut self, delta: isize) {
        self.resize_inspector_percent(shifted(self.inspector_percent, delta));
    }

    /// Move the dock boundary by `delta` rows.
    ///
    /// Positive moves the boundary up, making the dock taller.
    pub fn adjust_dock_height(&mut self, delta: isize) {
        self.resize_dock(shifted(self.dock_height, delta));
    }

    /// Fold or unfold the rail without losing its preferred width.
    pub fn toggle_rail(&mut self) {
        self.rail_collapsed = !self.rail_collapsed;
        if self.rail_collapsed && self.focus == Pane::Rail {
            self.focus = Pane::Conversation;
        }
    }

    /// Open or close the activity dock without touching the inspector.
    pub fn toggle_dock(&mut self) {
        self.dock_open = !self.dock_open;
        if !self.dock_open && self.focus == Pane::Dock {
            self.focus = Pane::Conversation;
        }
    }

    /// Show one activity tab, opening the dock when it is folded.
    pub fn select_dock(&mut self, tab: DockTab) {
        self.dock_open = true;
        self.dock_tab = tab;
    }

    /// Select the next activity tab, opening the dock when it is folded.
    pub fn cycle_dock(&mut self) {
        self.dock_open = true;
        self.dock_tab = self.dock_tab.next();
    }

    /// Select the previous activity tab, opening the dock when it is folded.
    pub fn cycle_dock_back(&mut self) {
        self.dock_open = true;
        self.dock_tab = self.dock_tab.previous();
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

    /// The rail rows the filter lets through, as indexes into the full list.
    ///
    /// Filtering never reorders: a row the background state touches keeps
    /// its place, and the selected row is only ever hidden by the filter
    /// itself, never by a status change.
    #[must_use]
    pub fn rail_visible(&self) -> Vec<usize> {
        let needle = self.rail_filter.to_lowercase();
        let matches = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);
        match self.rail_mode {
            RailMode::Sessions => self
                .rail
                .iter()
                .enumerate()
                .filter(|(_, entry)| {
                    matches(&entry.id) || matches(&entry.title) || matches(&entry.cwd)
                })
                .map(|(index, _)| index)
                .collect(),
            RailMode::Files => self
                .rail_files
                .iter()
                .enumerate()
                .filter(|(_, path)| matches(path))
                .map(|(index, _)| index)
                .collect(),
        }
    }

    /// Keep the rail cursor on a row the filter still shows.
    pub fn select_visible_rail(&mut self) {
        match self.rail_mode {
            RailMode::Sessions => {
                let visible = self.rail_visible();
                if !visible.contains(&self.rail_selected) {
                    self.rail_selected = visible.first().copied().unwrap_or(0);
                }
            }
            RailMode::Files => {
                let rows = self.rail_rows();
                let paths: Vec<&str> = rows.iter().filter_map(RailRow::path).collect();
                let current = self.rail_cursor_path.as_deref();
                if !current.is_some_and(|path| paths.contains(&path)) {
                    self.rail_cursor_path = paths.first().map(|path| (*path).to_owned());
                }
            }
        }
    }

    /// Move the rail cursor by `delta` visible rows.
    pub fn move_rail(&mut self, delta: isize) {
        match self.rail_mode {
            RailMode::Sessions => {
                let visible = self.rail_visible();
                if visible.is_empty() {
                    self.rail_selected = 0;
                    return;
                }
                let position = visible
                    .iter()
                    .position(|index| *index == self.rail_selected)
                    .unwrap_or(0);
                let last = visible.len() - 1;
                let next = (position as isize)
                    .saturating_add(delta)
                    .clamp(0, last as isize) as usize;
                self.rail_selected = visible[next];
            }
            RailMode::Files => {
                let paths: Vec<String> = self
                    .rail_rows()
                    .iter()
                    .filter_map(|row| row.path().map(str::to_owned))
                    .collect();
                if paths.is_empty() {
                    self.rail_cursor_path = None;
                    return;
                }
                let position = self
                    .rail_cursor_path
                    .as_ref()
                    .and_then(|cursor| paths.iter().position(|path| path == cursor))
                    .unwrap_or(0);
                let last = paths.len() - 1;
                let next = (position as isize)
                    .saturating_add(delta)
                    .clamp(0, last as isize) as usize;
                self.rail_cursor_path = Some(paths[next].clone());
            }
        }
    }

    /// The rows the rail draws, headers and tree nodes included.
    ///
    /// Sessions group contiguously by root (the entry cache is sorted by
    /// root, so one header serves each group). Files show a tree when no
    /// filter runs and a flat match list while one does.
    #[must_use]
    pub fn rail_rows(&self) -> Vec<RailRow> {
        match self.rail_mode {
            RailMode::Sessions => {
                let mut rows = Vec::new();
                let mut previous: Option<&str> = None;
                for index in self.rail_visible() {
                    let entry = &self.rail[index];
                    if previous != Some(entry.cwd.as_str()) {
                        rows.push(RailRow::Header(entry.cwd.clone()));
                        previous = Some(entry.cwd.as_str());
                    }
                    rows.push(RailRow::Session(index));
                }
                rows
            }
            RailMode::Files => {
                if !self.rail_filter.is_empty() {
                    return self
                        .rail_visible()
                        .into_iter()
                        .map(|index| RailRow::File {
                            path: self.rail_files[index].clone(),
                            depth: 0,
                        })
                        .collect();
                }
                let mut rows = Vec::new();
                self.walk_file_tree("", 0, &mut rows);
                rows
            }
        }
    }

    /// Append one directory level of the file tree, recursing into expanded
    /// directories. Directories sort before files, then by name.
    fn walk_file_tree(&self, dir: &str, depth: usize, rows: &mut Vec<RailRow>) {
        use std::collections::BTreeMap;
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let mut children: BTreeMap<String, bool> = BTreeMap::new();
        for path in &self.rail_files {
            let Some(rest) = path.strip_prefix(&prefix) else {
                continue;
            };
            if rest.is_empty() {
                continue;
            }
            let (name, below) = match rest.split_once('/') {
                Some((name, _)) => (name, true),
                None => (rest, false),
            };
            let slot = children.entry(name.to_owned()).or_insert(false);
            *slot = *slot || below;
        }
        let mut ordered: Vec<(String, bool)> = children.into_iter().collect();
        ordered.sort_by(|left, right| right.1.cmp(&left.1).then(left.0.cmp(&right.0)));
        for (name, is_dir) in ordered {
            let full = if dir.is_empty() {
                name.clone()
            } else {
                format!("{dir}/{name}")
            };
            if is_dir {
                rows.push(RailRow::Dir {
                    path: full.clone(),
                    depth,
                });
                if self.rail_expanded_dirs.contains(&full) {
                    self.walk_file_tree(&full, depth + 1, rows);
                }
            } else {
                rows.push(RailRow::File { path: full, depth });
            }
        }
    }

    /// The file-tree row under the Files-mode cursor, when there is one.
    #[must_use]
    pub fn rail_cursor_row(&self) -> Option<RailRow> {
        let cursor = self.rail_cursor_path.as_deref()?;
        self.rail_rows()
            .into_iter()
            .find(|row| row.path() == Some(cursor))
    }

    /// Expand or fold one file-tree directory.
    pub fn toggle_rail_dir(&mut self, path: &str) {
        if !self.rail_expanded_dirs.remove(path) {
            self.rail_expanded_dirs.insert(path.to_owned());
        }
        self.rail_cursor_path = Some(path.to_owned());
    }

    /// Move focus to the next pane this band can show.
    ///
    /// The dock joins the cycle only while it is open: a folded dock has no
    /// border to focus, and landing on it would strand the keys.
    pub fn cycle_focus(&mut self) {
        let rail = self.band.has_rail() && !self.rail_collapsed;
        self.focus = match self.focus {
            Pane::Rail => Pane::Conversation,
            Pane::Conversation => Pane::Inspector,
            Pane::Inspector => {
                if self.dock_open {
                    Pane::Dock
                } else if rail {
                    Pane::Rail
                } else {
                    Pane::Conversation
                }
            }
            Pane::Dock => {
                if rail {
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

    /// The strip index of the tab for a fixed view, when it is present.
    #[must_use]
    pub fn tab_index_for(&self, kind: Inspector) -> Option<usize> {
        self.tabs
            .iter()
            .position(|tab| tab.inspector() == kind && !tab.is_file())
    }

    /// The tab the strip should highlight.
    ///
    /// The stored active index wins while it still names the view on screen;
    /// a view set directly (a restore, a test) reconciles to its own tab.
    #[must_use]
    pub fn active_tab_index(&self) -> usize {
        if self.tabs.is_empty() {
            return 0;
        }
        let stored = self.active_tab.min(self.tabs.len() - 1);
        let matches = |index: usize| {
            let tab = &self.tabs[index];
            tab.inspector() == self.inspector
                && (!tab.is_file()
                    || self.file_view.as_ref().is_none_or(
                        |view| matches!(tab, InspectorTab::File { path } if path == &view.path),
                    ))
        };
        if matches(stored) {
            return stored;
        }
        self.tabs
            .iter()
            .position(|tab| {
                tab.inspector() == self.inspector
                    && (!tab.is_file()
                        || self.file_view.as_ref().is_none_or(
                            |view| matches!(tab, InspectorTab::File { path } if path == &view.path),
                        ))
            })
            .unwrap_or(stored)
    }

    /// Copy the showing document back into its tab's stored view.
    fn save_active_file_view(&mut self) {
        if self.inspector != Inspector::File {
            return;
        }
        let Some(view) = self.file_view.clone() else {
            return;
        };
        if let Some(slot) = self
            .file_tabs
            .iter_mut()
            .find(|stored| stored.path == view.path)
        {
            *slot = view;
        }
    }

    /// Make a fixed view the active tab, opening the inspector onto it.
    fn activate_fixed(&mut self, kind: Inspector) {
        self.save_active_file_view();
        self.inspector = kind;
        if let Some(index) = self.tab_index_for(kind) {
            self.active_tab = index;
        }
        self.inspector_open = true;
        self.focus = Pane::Inspector;
    }

    /// Show the evidence view for the selected row.
    pub fn show_row(&mut self) {
        self.activate_fixed(Inspector::Row);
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
        self.scope = scope;
        self.activate_fixed(Inspector::Changes);
    }

    /// Show the checks pane, keeping whatever pane state the person left.
    pub fn show_checks(&mut self) {
        self.activate_fixed(Inspector::Checks);
        self.checks_scroll = 0;
    }

    /// Show `view` in the file inspector, reusing its tab when one is open.
    ///
    /// Reopening a path replaces its stored lines with the fresh read; the
    /// scroll anchor comes from the new read, the same as a first open.
    pub fn show_file(&mut self, view: crate::file_view::FileView) {
        self.save_active_file_view();
        let path = view.path.clone();
        let existing = self
            .tabs
            .iter()
            .position(|tab| matches!(tab, InspectorTab::File { path: open } if *open == path));
        let index = match existing {
            Some(index) => {
                if let Some(slot) = self.file_tabs.iter_mut().find(|stored| stored.path == path) {
                    *slot = view.clone();
                } else {
                    self.file_tabs.push(view.clone());
                }
                index
            }
            None => {
                self.evict_oldest_file_tab();
                self.tabs.push(InspectorTab::File { path: path.clone() });
                self.file_tabs.push(view.clone());
                self.tabs.len() - 1
            }
        };
        self.file_view = Some(view);
        self.inspector = Inspector::File;
        self.active_tab = index;
        self.inspector_open = true;
        self.focus = Pane::Inspector;
    }

    /// Show the background-processes pane.
    pub fn show_processes(&mut self) {
        self.activate_fixed(Inspector::Processes);
        self.processes_scroll = 0;
    }

    /// Show the review summary tab.
    pub fn show_review(&mut self) {
        self.activate_fixed(Inspector::Review);
    }

    /// Show the page-capture view, adding its tab the first time.
    pub fn show_preview(&mut self) {
        if !self.tabs.contains(&InspectorTab::Preview) {
            self.evict_oldest_file_tab();
            self.tabs.push(InspectorTab::Preview);
        }
        self.activate_fixed(Inspector::Preview);
    }

    /// Drop the oldest document tab when the strip is at its cap.
    fn evict_oldest_file_tab(&mut self) {
        while self.tabs.len() >= MAX_INSPECTOR_TABS {
            let Some(position) = self
                .tabs
                .iter()
                .position(|tab| tab.is_file() && self.tabs.iter().position(|t| t == tab).is_some())
                .filter(|index| *index != self.active_tab_index())
            else {
                return;
            };
            let removed = self.tabs.remove(position);
            if let InspectorTab::File { path } = &removed {
                self.file_tabs.retain(|view| &view.path != path);
            }
            if position < self.active_tab {
                self.active_tab -= 1;
            }
        }
    }

    /// Store a restored document's read under its tab.
    ///
    /// A tab restored from a saved view has a path but no lines until the
    /// app reads it; this is where that read lands.
    pub fn store_file_view(&mut self, view: crate::file_view::FileView) {
        let path = view.path.clone();
        if let Some(slot) = self.file_tabs.iter_mut().find(|stored| stored.path == path) {
            *slot = view.clone();
        } else if self
            .tabs
            .iter()
            .any(|tab| matches!(tab, InspectorTab::File { path: open } if *open == path))
        {
            self.file_tabs.push(view.clone());
        } else {
            return;
        }
        let active = self.active_tab_index();
        if self.inspector == Inspector::File
            && matches!(&self.tabs[active], InspectorTab::File { path: open } if *open == path)
        {
            self.file_view = Some(view);
        }
    }

    /// Replace the tab list with a restored session's descriptors.
    ///
    /// Focus and openness are the snapshot's to set; this only rebuilds the
    /// strip and points the active view at its tab.
    pub fn restore_tabs(&mut self, descriptors: &[String], active: usize) {
        let mut tabs: Vec<InspectorTab> = descriptors
            .iter()
            .filter_map(|text| InspectorTab::from_descriptor(text))
            .collect();
        if tabs.is_empty() {
            tabs = InspectorTab::fixed().to_vec();
        }
        self.tabs = tabs;
        self.active_tab = active.min(self.tabs.len() - 1);
        match self.tabs[self.active_tab].clone() {
            InspectorTab::File { path } => {
                self.inspector = Inspector::File;
                self.file_view = self
                    .file_tabs
                    .iter()
                    .find(|view| view.path == path)
                    .cloned();
            }
            tab => self.inspector = tab.inspector(),
        }
    }

    /// Show the tab at `index`, keeping every tab's own state.
    pub fn activate_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() {
            return false;
        }
        self.save_active_file_view();
        self.active_tab = index;
        match self.tabs[index].clone() {
            InspectorTab::File { path } => {
                self.inspector = Inspector::File;
                self.file_view = self
                    .file_tabs
                    .iter()
                    .find(|view| view.path == path)
                    .cloned();
            }
            tab => self.inspector = tab.inspector(),
        }
        self.inspector_open = true;
        self.focus = Pane::Inspector;
        true
    }

    /// Show the next or previous tab, wrapping at both ends.
    pub fn cycle_tab(&mut self, forward: bool) {
        if self.tabs.is_empty() {
            return;
        }
        let current = self.active_tab_index();
        let next = if forward {
            (current + 1) % self.tabs.len()
        } else if current == 0 {
            self.tabs.len() - 1
        } else {
            current - 1
        };
        self.activate_tab(next);
    }

    /// Close the tab at `index`; only document tabs close.
    pub fn close_tab(&mut self, index: usize) -> bool {
        if index >= self.tabs.len() || !self.tabs[index].is_file() {
            return false;
        }
        self.save_active_file_view();
        let InspectorTab::File { path } = self.tabs[index].clone() else {
            return false;
        };
        let stored = self
            .file_tabs
            .iter()
            .find(|view| view.path == path)
            .cloned();
        let closed = if index == self.active_tab_index() {
            self.file_view.clone().or(stored)
        } else {
            stored
        };
        if let Some(view) = closed {
            self.closed_file_tabs.push(view);
            if self.closed_file_tabs.len() > MAX_INSPECTOR_TABS {
                self.closed_file_tabs.remove(0);
            }
        }
        self.tabs.remove(index);
        self.file_tabs.retain(|view| view.path != path);
        if index <= self.active_tab {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        if self.tabs.is_empty() {
            self.tabs = InspectorTab::fixed().to_vec();
            self.active_tab = 0;
        }
        self.file_view = None;
        self.activate_tab(self.active_tab_index());
        true
    }

    /// Close the showing tab when it is a document.
    pub fn close_active_tab(&mut self) -> bool {
        self.close_tab(self.active_tab_index())
    }

    /// Reopen the most recently closed document, scroll and all.
    pub fn reopen_closed_tab(&mut self) -> bool {
        let Some(view) = self.closed_file_tabs.pop() else {
            return false;
        };
        self.show_file(view);
        true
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
        if self.focus == Pane::Dock && self.dock_open {
            self.dock_open = false;
            self.focus = Pane::Conversation;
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

/// `value` moved by a signed `delta`, saturating at the ends of `u16`.
fn shifted(value: u16, delta: isize) -> u16 {
    if delta >= 0 {
        value.saturating_add(u16::try_from(delta).unwrap_or(u16::MAX))
    } else {
        value.saturating_sub(u16::try_from(delta.unsigned_abs()).unwrap_or(u16::MAX))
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
    fn the_rail_cursor_walks_only_the_rows_the_filter_shows() {
        let entry = |id: &str, title: &str| RailEntry {
            id: id.to_owned(),
            title: title.to_owned(),
            cwd: "/w".to_owned(),
            state: RailState::Saved,
        };
        let mut workspace = WorkspaceState {
            rail: vec![
                entry("a", "auth migration"),
                entry("b", "ui polish"),
                entry("c", "auth tests"),
            ],
            rail_filter: "AUTH".to_owned(),
            ..WorkspaceState::default()
        };
        assert_eq!(workspace.rail_visible(), vec![0, 2]);
        workspace.select_visible_rail();
        assert_eq!(workspace.rail_selected, 0);
        workspace.move_rail(1);
        assert_eq!(workspace.rail_selected, 2);
        workspace.move_rail(1);
        assert_eq!(
            workspace.rail_selected, 2,
            "the cursor stops at the last visible row"
        );
        workspace.move_rail(-9);
        assert_eq!(workspace.rail_selected, 0);
    }

    #[test]
    fn session_rows_group_under_their_root_headers() {
        let entry = |id: &str, cwd: &str| RailEntry {
            id: id.to_owned(),
            title: id.to_owned(),
            cwd: cwd.to_owned(),
            state: RailState::Saved,
        };
        let mut workspace = WorkspaceState {
            rail: vec![entry("a", "/one"), entry("b", "/one"), entry("c", "/two")],
            ..WorkspaceState::default()
        };
        assert_eq!(
            workspace.rail_rows(),
            vec![
                RailRow::Header("/one".to_owned()),
                RailRow::Session(0),
                RailRow::Session(1),
                RailRow::Header("/two".to_owned()),
                RailRow::Session(2),
            ]
        );
        workspace.rail_filter = "c".to_owned();
        assert_eq!(
            workspace.rail_rows(),
            vec![RailRow::Header("/two".to_owned()), RailRow::Session(2)]
        );
    }

    #[test]
    fn file_rows_form_a_tree_that_expands_directories() {
        let mut workspace = WorkspaceState {
            rail_mode: RailMode::Files,
            rail_files: vec![
                "README.md".to_owned(),
                "src/lib.rs".to_owned(),
                "src/other.rs".to_owned(),
                "src/net/tcp.rs".to_owned(),
            ],
            ..WorkspaceState::default()
        };
        // Collapsed: directories first, then root files; nothing below src.
        assert_eq!(
            workspace.rail_rows(),
            vec![
                RailRow::Dir {
                    path: "src".to_owned(),
                    depth: 0
                },
                RailRow::File {
                    path: "README.md".to_owned(),
                    depth: 0
                },
            ]
        );
        workspace.toggle_rail_dir("src");
        assert_eq!(
            workspace.rail_rows(),
            vec![
                RailRow::Dir {
                    path: "src".to_owned(),
                    depth: 0
                },
                RailRow::Dir {
                    path: "src/net".to_owned(),
                    depth: 1
                },
                RailRow::File {
                    path: "src/lib.rs".to_owned(),
                    depth: 1
                },
                RailRow::File {
                    path: "src/other.rs".to_owned(),
                    depth: 1
                },
                RailRow::File {
                    path: "README.md".to_owned(),
                    depth: 0
                },
            ]
        );
        // The cursor walks tree rows and lands on a file Enter can open.
        workspace.select_visible_rail();
        workspace.move_rail(2);
        assert_eq!(
            workspace.rail_cursor_row(),
            Some(RailRow::File {
                path: "src/lib.rs".to_owned(),
                depth: 1
            })
        );
        // A filter flattens the tree to matches.
        workspace.rail_filter = "tcp".to_owned();
        workspace.select_visible_rail();
        assert_eq!(
            workspace.rail_cursor_row(),
            Some(RailRow::File {
                path: "src/net/tcp.rs".to_owned(),
                depth: 0
            })
        );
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
    fn an_open_dock_joins_the_focus_cycle_and_back_folds_it() {
        let mut workspace = WorkspaceState {
            band: Band::Wide,
            dock_open: true,
            ..WorkspaceState::default()
        };
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Inspector);
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Dock);
        workspace.cycle_focus();
        assert_eq!(workspace.focus, Pane::Rail);
        workspace.focus = Pane::Dock;
        assert!(workspace.back());
        assert!(!workspace.dock_open);
        assert_eq!(workspace.focus, Pane::Conversation);
    }

    #[test]
    fn saved_names_round_trip_for_panes_and_dock_tabs() {
        for pane in [Pane::Rail, Pane::Conversation, Pane::Inspector, Pane::Dock] {
            assert_eq!(Pane::from_name(pane.name()), Some(pane));
        }
        for tab in [DockTab::Checks, DockTab::Processes, DockTab::Timeline] {
            assert_eq!(DockTab::from_name(tab.name()), Some(tab));
        }
        assert_eq!(Pane::from_name("modal"), None);
        assert_eq!(DockTab::from_name("agents"), None);
    }

    fn document(path: &str, scroll: usize) -> crate::file_view::FileView {
        crate::file_view::FileView {
            path: path.to_owned(),
            line: None,
            lines: vec!["one".to_owned(), "two".to_owned()],
            problem: None,
            scroll,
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

    #[test]
    fn switching_tabs_preserves_each_documents_scroll() {
        let mut workspace = WorkspaceState::default();
        workspace.open(1);
        workspace.show_file(document("src/a.rs", 0));
        workspace.file_view.as_mut().expect("view").scroll = 1;
        workspace.show_checks();
        assert_eq!(workspace.inspector, Inspector::Checks);
        let file_tab = workspace
            .tabs
            .iter()
            .position(|tab| tab.is_file())
            .expect("file tab");
        assert!(workspace.activate_tab(file_tab));
        assert_eq!(workspace.inspector, Inspector::File);
        assert_eq!(workspace.file_view.as_ref().expect("view").scroll, 1);
    }

    #[test]
    fn closing_a_document_tab_reopens_it_with_its_scroll() {
        let mut workspace = WorkspaceState::default();
        workspace.open(1);
        workspace.show_file(document("src/a.rs", 1));
        assert!(workspace.close_active_tab());
        assert_ne!(workspace.inspector, Inspector::File);
        assert!(workspace.reopen_closed_tab());
        assert_eq!(workspace.inspector, Inspector::File);
        assert_eq!(workspace.file_view.as_ref().expect("view").scroll, 1);
        assert!(!workspace.close_tab(0), "a fixed view does not close");
    }

    #[test]
    fn the_strip_caps_at_twenty_four_tabs_by_evicting_the_oldest_document() {
        let mut workspace = WorkspaceState::default();
        workspace.open(1);
        for index in 0..30 {
            workspace.show_file(document(&format!("src/f{index}.rs"), 0));
        }
        assert_eq!(workspace.tabs.len(), MAX_INSPECTOR_TABS);
        assert!(
            !workspace
                .tabs
                .iter()
                .any(|tab| matches!(tab, InspectorTab::File { path } if path == "src/f0.rs")),
            "the oldest document was evicted: {:?}",
            workspace.tabs
        );
        assert_eq!(
            workspace.file_view.expect("view").path,
            "src/f29.rs",
            "the newest document stays showing"
        );
    }

    #[test]
    fn restored_tab_descriptors_rebuild_the_strip() {
        let mut workspace = WorkspaceState::default();
        workspace.restore_tabs(
            &[
                "row".to_owned(),
                "changes".to_owned(),
                "file:src/a.rs".to_owned(),
            ],
            2,
        );
        assert_eq!(workspace.tabs.len(), 3);
        assert_eq!(workspace.inspector, Inspector::File);
        assert_eq!(workspace.tabs[2].descriptor(), "file:src/a.rs");
    }

    #[test]
    fn grabbing_a_splitter_where_it_sits_does_not_move_it() {
        let mut workspace = WorkspaceState::default();
        let body = ratatui::layout::Rect::new(0, 0, 200, 40);
        // At the default 34% of 200, the inspector starts at column 132.
        workspace.resize_at(SplitterKind::Inspector, body, 132, 5);
        assert_eq!(workspace.inspector_percent, 34);
        workspace.resize_at(SplitterKind::Rail, body, 25, 5);
        assert_eq!(workspace.rail_width, 26);
        workspace.resize_dock_at(body, 32);
        assert_eq!(workspace.dock_height, 8);
    }

    #[test]
    fn a_drag_outside_the_body_saturates_instead_of_wrapping() {
        let mut workspace = WorkspaceState::default();
        let body = ratatui::layout::Rect::new(10, 5, 160, 40);
        workspace.resize_at(SplitterKind::Rail, body, u16::MAX, u16::MAX);
        assert_eq!(workspace.rail_width, layout::MAX_RAIL);
        workspace.resize_at(SplitterKind::Inspector, body, 0, 0);
        assert_eq!(workspace.inspector_percent, 60);
        workspace.resize_at(SplitterKind::Dock, body, 0, u16::MAX);
        assert_eq!(workspace.dock_height, layout::MIN_DOCK_HEIGHT);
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
