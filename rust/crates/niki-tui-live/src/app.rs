//! The screen's own state: the composer, the transcript, the status bar and the
//! keys that move between them.
//!
//! Everything here is synchronous and terminal-free, so a test can type a
//! prompt, feed [`AgentEvent`]s and assert exactly what the screen would draw
//! (RULES.md 8, 4).

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use niki_agent::{
    AgentEvent, Approval, ApprovalRequest, Compaction, ContextReport, RunOutcome, SessionUsage,
    StopReason, Usage,
};
use niki_commands::SlashCommand;
use niki_config::{Config, Protocol};
use niki_policy::{AllowList, Decision, Mode, ProgramAllow, WriteAccess, decide};
use niki_provider::{Image, Message};
use niki_render::{DiffTheme, Glyphs};
use niki_session::{SavedImage, SessionId, SessionStore, Summary};
use niki_skills::SkillCatalog;
use niki_tools::{AskRequest, CommandOutcome, ProcessInfo, Processes, StopOutcome};
use niki_tui::{Action, Keymap, chord_label};
use niki_tui_modals::{
    ApprovalModal, ConnectModal, ConnectRequest, DraftEntry, DraftPicker, HelpOverlay, Modal,
    ModelPicker, Outcome, PaletteEntry, PaletteKind, PaletteModal, QuestionModal, QuestionReply,
    ReceiptItem, ReceiptModal, ReceiptTarget, Setting, SettingsModal, SettingsState, StatusCard,
    StatusField, ThreadEntry, ThreadPicker, TrustModal, describe,
};
use niki_tui_themes::{Effects, GlyphMode, Motion, NIKI, PALETTES, Palette, next_palette, palette};

use crate::attach;
use crate::change::{self, Anchor, ChangeSet, EditRecord, Scope};
use crate::checks::{self, CheckRecord};
use crate::completion::Completion;
use crate::composer::Composer;
use crate::diagnostics::FrameStats;
use crate::diff_source::{self, DiffSection};
use crate::history::History;
use crate::motion;
use crate::review;
use crate::scroll::Scroll;
use crate::status::{
    Status, TurnResult, TurnState, TurnSummary, context_percentage, describe_context,
    format_elapsed, format_tokens,
};
use crate::status_script::StatusScript;
use crate::transcript::{Row, RowKind, Transcript};
use crate::transcript_overlay::TranscriptOverlay;
use crate::usage::CommandUsage;
use crate::workspace::{
    AnchorState, Band, Inspector, Pane, RailEntry, RailState, WorkspaceState, attachment_reference,
};

/// Lines the composer grows to before it scrolls its own text.
const MAX_COMPOSER_LINES: u16 = 5;
/// Lines one wheel notch moves the transcript.
pub const WHEEL_LINES: usize = 3;
/// Newest rows `/compact` keeps in the view.
const COMPACT_KEEP_ROWS: usize = 12;
/// How many sessions `/resume` lists.
const RESUME_LIMIT: usize = 20;
/// How long after one Esc a second one restores the last prompt.
const BACKTRACK_WINDOW: Duration = Duration::from_secs(2);
/// Longest paste kept in the composer as text, in characters.
const PASTE_LIMIT_CHARS: usize = 400;
/// Most lines a paste may have before it collapses to a chip.
const PASTE_LIMIT_LINES: usize = 8;
/// Sessions whose unsent draft is kept when the view switches away.
const DRAFT_SESSIONS: usize = 64;
/// How long a turn may run before its spinner animates, so a fast answer
/// does not flash a frame.
const SPINNER_DELAY: Duration = Duration::from_millis(150);
/// Sessions whose workspace selection and pin are remembered.
const WORKSPACE_MEMORY: usize = 32;

/// What one session had selected and pinned when the person left it.
///
/// This is view state, not model history: the transcript, the agent and the
/// store are unaffected by a switch. A pinned anchor is restored by identity
/// and the change view re-collects, so an edit that moved the hunk shows as
/// `moved` or `stale` rather than silently pointing at a different line.
#[derive(Debug, Clone)]
struct WorkspaceSnapshot {
    /// Whether the workspace layout was open when the person left.
    open: bool,
    anchor: Option<Anchor>,
    selected: Option<usize>,
    pinned: Option<usize>,
    inspector: Inspector,
    scope: Scope,
    expanded: Option<String>,
    file: usize,
    hunk: usize,
    change_scroll: usize,
    transcript_scroll: usize,
}

/// The display state a session reopens with, and the facts resume reports.
///
/// This is view state, never model history. It is stored as one opaque JSON row
/// beside the session so a restart can put the selection and the latest check
/// back without replaying or re-running anything.
#[derive(Debug, Clone)]
struct SavedView {
    snapshot: WorkspaceSnapshot,
    /// Command and exit word of the newest check when the view was saved.
    check: Option<(String, String)>,
    /// Digest of the change view the check belongs to, when one was collected.
    revision: Option<String>,
    /// `git HEAD` plus `git status` digest when the view was saved.
    tree: Option<String>,
}

impl SavedView {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        if value.get("v")?.as_u64()? != 1 {
            return None;
        }
        let inspector = match value.get("inspector")?.as_str()? {
            "row" => Inspector::Row,
            "changes" => Inspector::Changes,
            "checks" => Inspector::Checks,
            "processes" => Inspector::Processes,
            _ => return None,
        };
        let scope = match value.get("scope")?.as_str()? {
            "this-turn" => Scope::ThisTurn,
            "working-tree" => Scope::WorkingTree,
            "all-files" => Scope::AllFiles,
            _ => return None,
        };
        let anchor = match value.get("anchor") {
            Some(serde_json::Value::Null) | None => None,
            Some(anchor) => Some(Anchor {
                path: anchor.get("path")?.as_str()?.to_owned(),
                fingerprint: anchor.get("fingerprint")?.as_str()?.to_owned(),
                old_start: u32::try_from(anchor.get("old_start")?.as_u64()?).ok()?,
                new_start: u32::try_from(anchor.get("new_start")?.as_u64()?).ok()?,
                new_end: u32::try_from(anchor.get("new_end")?.as_u64()?).ok()?,
            }),
        };
        let open = value
            .get("open")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let selected = value
            .get("selected")
            .and_then(serde_json::Value::as_u64)
            .and_then(|index| usize::try_from(index).ok());
        let pinned = value
            .get("pinned")
            .and_then(serde_json::Value::as_u64)
            .and_then(|index| usize::try_from(index).ok());
        let expanded = value
            .get("expanded")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned);
        let check = match value.get("check") {
            Some(serde_json::Value::Null) | None => None,
            Some(check) => Some((
                check.get("command")?.as_str()?.to_owned(),
                check.get("word")?.as_str()?.to_owned(),
            )),
        };
        Some(Self {
            snapshot: WorkspaceSnapshot {
                open,
                anchor,
                selected,
                pinned,
                inspector,
                scope,
                expanded,
                file: usize::try_from(value.get("file")?.as_u64()?).ok()?,
                hunk: usize::try_from(value.get("hunk")?.as_u64()?).ok()?,
                change_scroll: usize::try_from(value.get("change_scroll")?.as_u64()?).ok()?,
                transcript_scroll: usize::try_from(value.get("transcript_scroll")?.as_u64()?)
                    .ok()?,
            },
            check,
            revision: value
                .get("revision")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
            tree: value
                .get("tree")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned),
        })
    }

    fn to_json(&self) -> serde_json::Value {
        let snapshot = &self.snapshot;
        serde_json::json!({
            "v": 1,
            "open": snapshot.open,
            "anchor": snapshot.anchor.as_ref().map(|anchor| serde_json::json!({
                "path": anchor.path,
                "fingerprint": anchor.fingerprint,
                "old_start": anchor.old_start,
                "new_start": anchor.new_start,
                "new_end": anchor.new_end,
            })),
            "selected": snapshot.selected,
            "pinned": snapshot.pinned,
            "inspector": match snapshot.inspector {
                Inspector::Row => "row",
                Inspector::Changes => "changes",
                Inspector::Checks => "checks",
                Inspector::Processes => "processes",
            },
            "scope": match snapshot.scope {
                Scope::ThisTurn => "this-turn",
                Scope::WorkingTree => "working-tree",
                Scope::AllFiles => "all-files",
            },
            "expanded": snapshot.expanded,
            "file": snapshot.file,
            "hunk": snapshot.hunk,
            "change_scroll": snapshot.change_scroll,
            "transcript_scroll": snapshot.transcript_scroll,
            "check": self.check.as_ref().map(|(command, word)| serde_json::json!({
                "command": command,
                "word": word,
            })),
            "revision": self.revision,
            "tree": self.tree,
        })
    }
}

/// A digest of `git HEAD` and `git status` for `root`, when it is a repository.
///
/// The value is compared across restarts to say whether the tree moved while
/// Niki was closed. A non-repository, or a host without `git`, yields `None`
/// and the resume line stays silent rather than guessing.
fn tree_stamp(root: &str) -> Option<String> {
    let head = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()?;
    if !head.status.success() {
        return None;
    }
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["status", "--porcelain", "-z"])
        .output()
        .ok()?;
    let mut bytes = head.stdout;
    bytes.push(0);
    bytes.extend_from_slice(&status.stdout);
    Some(niki_session::digest(&bytes))
}

/// One configured MCP server and what became of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServerInfo {
    /// Name after `[mcp_servers.<name>]`.
    pub name: String,
    /// Transport in one line: the command or the URL.
    pub transport: String,
    /// Tools the server advertised; zero when it failed.
    pub tools: usize,
    /// Why the server is not usable, when it is not.
    pub error: Option<String>,
}

/// What a session starts with.
#[derive(Debug, Clone)]
pub struct SessionInfo {
    /// Model spec, `provider:model`.
    pub model: String,
    /// Approval mode to start in.
    pub mode: Mode,
    /// Directory the tools are rooted at.
    pub cwd: PathBuf,
}

/// What the screen asks the host to do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Run this prompt as a turn.
    Submit(String),
    /// Run this prompt with images attached.
    SubmitImages {
        /// What the person typed, chips and all.
        text: String,
        /// The images the chips still name.
        images: Vec<Image>,
    },
    /// Hand this line to the turn that is running.
    Steer(String),
    /// Run this `!` line locally, without the model.
    Shell(String),
    /// Drop the newest prompt and its answer from the agent's history.
    Rewind,
    /// Stop the running turn; its output stays on screen.
    Cancel,
    /// Leave the application.
    Quit,
    /// The approval mode changed.
    Mode(Mode),
    /// The person answered the approval prompt.
    Answer(Approval),
    /// The person answered, or dismissed, a structured question.
    AnswerQuestion(QuestionReply),
    /// Start a new session: drop the in-memory "for this session" rules and
    /// the conversation the next prompt would continue.
    ClearApprovals,
    /// Replace the conversation the next prompt continues.
    LoadHistory(Vec<Message>),
    /// The person chose a model spec.
    SelectModel(String),
    /// Compact the agent's history through its provider.
    Compact,
    /// Ask the agent for a short recap of the conversation so far.
    Recap,
    /// Ask the agent for its context report.
    Context,
    /// Ask for the split of what the next request would inject.
    Audit,
    /// Check for a newer release and install it over this binary.
    Update,
    /// Read a local page's structure in a headless browser.
    Preview(String),
    /// Take a PNG of a local page, whole viewport or one selector.
    Screenshot {
        /// The page to open.
        url: String,
        /// The element to capture instead of the viewport.
        selector: Option<String>,
    },
    /// Replace the agent's system prompt, recomposed after `/init`.
    RefreshSystem(String),
    /// Put this text on the terminal clipboard.
    Copy(String),
    /// Hand the draft to the person's editor.
    EditPrompt,
}

/// The bytes the settings screen last read from `config.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
enum ConfigBaseline {
    /// No file was named, or it could not be read; the screen must not write.
    #[default]
    Unknown,
    /// The file did not exist when the screen opened.
    Missing,
    /// The bytes the file held.
    Read(Vec<u8>),
}

/// What saving one settings row did.
#[derive(Debug, Clone, PartialEq, Eq)]
enum UiWrite {
    /// The file now holds the key.
    Written,
    /// There is no file to write; the session keeps the value.
    SessionOnly,
    /// The file changed since it was read; nothing was written.
    Conflict,
    /// The read, temporary file or rename failed.
    Error(String),
}

/// Whether the `[ui]` table in `bytes` sets `key`.
///
/// The settings screen only needs to answer "did the file choose this value or
/// is it a default", so a line scan is enough; a value containing `#` cannot
/// turn a different key into a match.
fn config_has_ui_key(bytes: &[u8], key: &str) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut in_ui = false;
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.starts_with('[') {
            in_ui = line == "[ui]";
            continue;
        }
        if in_ui {
            if let Some((name, _)) = line.split_once('=') {
                if name.trim() == key {
                    return true;
                }
            }
        }
    }
    false
}

/// The whole screen state.
pub struct App {
    /// The conversation.
    pub transcript: Transcript,
    /// The prompt being typed.
    pub composer: Composer,
    /// The one-line summary.
    pub status: Status,
    /// How far the transcript is scrolled back.
    pub scroll: Scroll,
    /// Colours in use.
    pub palette: &'static Palette,
    /// How many colours the terminal shows; the finished frame is repainted
    /// to fit.
    pub color_depth: niki_tui_themes::ColorDepth,
    /// Which marker registry to draw with.
    pub glyphs: GlyphMode,
    /// Whether the spinner may animate.
    pub motion: Motion,
    /// Which named effects are drawn at all.
    pub effects: Effects,
    /// The command waiting for the person's answer, if one is.
    pub pending: Option<ApprovalRequest>,
    /// The structured question waiting for the person's answer, if one is.
    pub question: Option<AskRequest>,
    /// The overlay on top of the screen, if one is open.
    pub modal: Option<Modal>,
    /// The whole conversation on one screen, opened by `Ctrl+T`.
    pub transcript_overlay: Option<TranscriptOverlay>,
    /// Wrapped transcript rows, reused across frames until their text, the
    /// width, the markers or the palette changes.
    pub(crate) transcript_cache: crate::ui::TranscriptCache,
    /// The chord table the window dispatches through; `[keys]` overrides it.
    keymap: Keymap,
    /// The models the configuration offers, for `/model`.
    pub models: ModelPicker,
    /// The configuration the session started from, for `/connect`.
    config: Option<Config>,
    /// The file it came from, when the host named one.
    config_path: Option<PathBuf>,
    /// The bytes the settings screen last read, so a write can refuse to
    /// replace a change made in between.
    config_baseline: ConfigBaseline,
    /// The skills discovery found for this session, shown by `/skills`.
    skills: SkillCatalog,
    /// The MCP servers the host connected, shown by `/mcp`.
    mcp: Vec<McpServerInfo>,
    /// Recomposes the system prompt after `/init` writes a file.
    refresh_system: Option<Arc<dyn Fn() -> String + Send + Sync>>,
    /// Records the workspace trust grant the app asked for, if the host can.
    trust_grant: Option<Arc<dyn Fn() -> Result<(), String> + Send + Sync>>,
    /// Rows the transcript viewport had at the last draw, so one PageUp moves
    /// one screenful.
    pub page: usize,
    /// The session store, when the host opened one.
    sessions: Option<SessionStore>,
    session: Option<SessionId>,
    /// First transcript row of the turn in flight, so only that turn is saved.
    turn_start: Option<usize>,
    /// The journal turn number of the turn in flight, counted within the
    /// session.
    journal_turn: u32,
    /// How many tool calls this turn has journaled.
    journal_calls: u32,
    /// Call ids whose start was journaled and whose end has not arrived.
    journal_pending: Vec<String>,
    /// Whether the journal write failure has already been reported this turn.
    journal_warned: bool,
    /// Files a successful tool call wrote or edited during the turn in flight,
    /// so the closing line counts each one once.
    turn_files: BTreeSet<String>,
    /// The path the tool call now running will write, if it is one of those.
    pending_file: Option<String>,
    /// The file the session store writes, when the host named it.
    session_file: Option<PathBuf>,
    /// Whether any turn has been written to the store yet.
    saved_turn: bool,
    /// Tool names the registry holds, for `/tools`.
    tools: Vec<String>,
    /// Prompts the arrows walk back through.
    history: History,
    /// How often each command has been run, for the list's order.
    usage: CommandUsage,
    /// Prompts typed while a turn was running, oldest first.
    queued: VecDeque<String>,
    /// Shell allow-list the live mode consults for a `!` line.
    allow: AllowList,
    /// Programs allowed for the rest of this session by the approval dialog.
    /// Cleared when a new session starts; never written to configuration.
    session_allow: ProgramAllow,
    /// Whether the host can put a `!` command's question to the person.
    approver: bool,
    /// Background shell work the turns started, when the host shares it.
    processes: Option<Arc<Processes>>,
    /// A `!` command waiting for its approval answer.
    local_shell: Option<String>,
    /// When Esc was last pressed with an empty composer.
    last_escape: Option<Instant>,
    /// The command list under the composer, when the draft matches one.
    completion: Option<Completion>,
    /// The draft whose command list Esc closed, until the draft changes.
    completion_closed: Option<String>,
    /// Unsent drafts, by session, so switching away and back keeps them.
    drafts: std::collections::BTreeMap<String, String>,
    /// Whether every tool row is drawn instead of the newest few.
    tools_expanded: bool,
    /// Pastes too long for the composer, in the order their chips were placed.
    pastes: Vec<String>,
    /// Images attached to the draft, in the order their chips were placed.
    images: Vec<Attached>,
    /// The number the next attachment takes. It never repeats, so deleting a
    /// chip leaves a gap rather than renumbering a surviving one.
    attach_serial: usize,
    /// References attached in this session, with the exact text each one put
    /// in the draft. The receipt uses the text to show and remove an item; a
    /// reference the person edited no longer matches and is left alone.
    evidence: Vec<Evidence>,
    /// The images the turn in flight was given, kept until the row is stored.
    turn_images: Vec<Image>,
    /// The files the running turn wrote, with the digests its write boundary
    /// recorded, so the inspector can prove which hunks are the agent's.
    turn_edits: Vec<EditRecord>,
    /// The writes of the newest turn that wrote anything, oldest first; what
    /// `/undo` puts back. A turn that writes nothing leaves them in place.
    undoable: Vec<EditRecord>,
    /// Whether the turn in flight has not written yet, so its first write
    /// replaces [`App::undoable`] rather than adding to the previous turn's.
    undo_fresh: bool,
    /// A line the next prompt carries for the model, such as what `/undo` put
    /// back, so the model does not assume its edits are still there.
    model_note: Option<String>,
    /// How `/takes` starts a headless run; `None` where takes are unavailable.
    take_runner: Option<crate::takes::TakeRunner>,
    /// The takes of the newest `/takes` prompt.
    takes: Option<crate::takes::TakeSet>,
    /// Shell calls this session recorded, for the checks pane. The list
    /// survives turns and is cleared when the session changes.
    checks: Vec<CheckRecord>,
    /// The id the next recorded check takes.
    next_check_id: u64,
    /// How many file mutations this session has applied. A check that finished
    /// before the current value is stale.
    edit_serial: u64,
    /// The command a shell call in flight named, so a dispatch failure can be
    /// recorded with the command it never ran.
    pending_check: Option<(String, PathBuf)>,
    /// The last change view the inspector collected.
    changes: Option<ChangeSet>,
    /// The collection in flight; a newer request replaces it.
    diff_job: Option<change::Job>,
    /// The request number the screen is waiting for.
    diff_generation: u64,
    /// Whether `Ctrl+Y` may write the clipboard escape.
    clipboard: bool,
    spinner: usize,
    /// Draw time and event counts, for `/debug`.
    frames: FrameStats,
    /// When the running turn was first seen, for the clock on the busy row.
    turn_clock: Option<Instant>,
    /// The `[status_line]` program, when the configuration names one.
    status_script: Option<StatusScript>,
    /// The state the newest request described, so an unchanged frame runs
    /// nothing.
    status_script_signature: Option<String>,
    /// Terminal size the footer program is told about in `COLUMNS`/`LINES`.
    viewport: (u16, u16),
    /// The optional workspace layout; classic mode leaves it closed.
    pub(crate) workspace: WorkspaceState,
    /// What each session had selected and pinned when the person left it.
    workspace_memory: BTreeMap<String, WorkspaceSnapshot>,
    /// Whether a failed view save has already been reported this session.
    view_warned: bool,
    /// Attention markers the person folded, by `<session>:<marker>`.
    dismissed_attention: BTreeSet<String>,
    /// The last page the preview inspector captured, kept until replaced.
    preview_capture: Option<niki_preview::Capture>,
    preview_screenshot: Option<niki_preview::Screenshot>,
    previous_screenshot: Option<niki_preview::Screenshot>,
    shot_serial: u64,
}

/// One reference attached to the draft, as the receipt lists it.
struct Evidence {
    /// The exact text the attach action inserted, newline included.
    text: String,
    /// The header line, for the receipt row.
    label: String,
    /// How many lines and characters the reference occupies.
    lines: usize,
    chars: usize,
    /// The edit serial when it was attached, so the receipt can say how old
    /// the evidence is.
    revision: u64,
}

/// One image attached to the draft, under the number its chip shows.
struct Attached {
    /// The number in `[image #N: name]`; unique for the session.
    number: usize,
    /// The bytes and the size read from them.
    image: Image,
}

impl App {
    /// Start an empty session.
    #[must_use]
    pub fn new(info: SessionInfo) -> Self {
        Self {
            transcript: Transcript::default(),
            composer: Composer::default(),
            status: Status::new(info.model, info.mode, info.cwd.display().to_string()),
            scroll: Scroll::default(),
            palette: &NIKI,
            color_depth: niki_tui_themes::ColorDepth::TrueColor,
            glyphs: GlyphMode::default(),
            motion: Motion::default(),
            effects: Effects::default(),
            pending: None,
            question: None,
            modal: None,
            transcript_overlay: None,
            keymap: Keymap::standard(),
            models: ModelPicker::default(),
            config: None,
            config_path: None,
            config_baseline: ConfigBaseline::Unknown,
            skills: SkillCatalog::default(),
            mcp: Vec::new(),
            refresh_system: None,
            trust_grant: None,
            page: 10,
            sessions: None,
            session: None,
            turn_start: None,
            journal_turn: 1,
            journal_calls: 0,
            journal_pending: Vec::new(),
            journal_warned: false,
            turn_files: BTreeSet::new(),
            pending_file: None,
            session_file: None,
            saved_turn: false,
            tools: Vec::new(),
            history: History::default(),
            usage: CommandUsage::default(),
            queued: VecDeque::new(),
            allow: AllowList::default(),
            session_allow: ProgramAllow::default(),
            approver: false,
            processes: None,
            local_shell: None,
            last_escape: None,
            completion: None,
            completion_closed: None,
            drafts: std::collections::BTreeMap::new(),
            tools_expanded: false,
            pastes: Vec::new(),
            images: Vec::new(),
            attach_serial: 0,
            evidence: Vec::new(),
            turn_images: Vec::new(),
            turn_edits: Vec::new(),
            undoable: Vec::new(),
            undo_fresh: false,
            model_note: None,
            take_runner: None,
            takes: None,
            checks: Vec::new(),
            next_check_id: 0,
            edit_serial: 0,
            pending_check: None,
            changes: None,
            diff_job: None,
            diff_generation: 0,
            clipboard: !clipboard_disabled(),
            spinner: 0,
            frames: FrameStats::new(),
            turn_clock: None,
            status_script: None,
            status_script_signature: None,
            // Terminal size the footer program is told about in `COLUMNS`/`LINES`.
            viewport: (80, 24),
            workspace: WorkspaceState::default(),
            workspace_memory: BTreeMap::new(),
            view_warned: false,
            dismissed_attention: BTreeSet::new(),
            preview_capture: None,
            preview_screenshot: None,
            previous_screenshot: None,
            shot_serial: 0,
            transcript_cache: crate::ui::TranscriptCache::default(),
        }
    }

    /// Switch palette, which is what `/theme` does.
    pub fn set_palette(&mut self, palette: &'static Palette) {
        self.palette = palette;
    }

    /// Replace the chord table, as the `[keys]` configuration does.
    pub fn set_keymap(&mut self, map: Keymap) {
        self.keymap = map;
    }

    /// The chord table in use.
    #[must_use]
    pub fn keymap(&self) -> &Keymap {
        &self.keymap
    }

    /// Offer these models to the model picker.
    pub fn set_models(&mut self, models: ModelPicker) {
        self.models = models;
    }

    /// Remember the configuration and the file it came from, which `/connect`
    /// reads and writes.
    pub fn set_config(&mut self, config: Config, path: PathBuf) {
        self.models = ModelPicker::from_config(&config);
        self.config = Some(config);
        self.config_path = Some(path);
    }

    /// Record the MCP servers the host tried, which `/mcp` prints.
    pub fn set_mcp(&mut self, servers: Vec<McpServerInfo>) {
        self.mcp = servers;
    }

    /// Offer the skills discovery found, which `/skills` prints.
    pub fn set_skills(&mut self, skills: SkillCatalog) {
        self.skills = skills;
    }

    /// Name the checked-out branch, which the state line shows next to the mode.
    pub fn set_branch(&mut self, branch: Option<String>) {
        self.status.set_branch(branch);
    }

    /// Let `/init` recompose the system prompt once it has written a file.
    ///
    /// The host owns the composition, so the screen only asks for the new text
    /// and hands it to the worker; a session that never runs `/init` never
    /// calls it.
    pub fn set_system_refresh(&mut self, refresh: impl Fn() -> String + Send + Sync + 'static) {
        self.refresh_system = Some(Arc::new(refresh));
    }

    /// Let the app record the workspace trust grant it asks about at startup.
    ///
    /// The host owns the store, so the screen only calls this closure when the
    /// person answers the question. A host that never calls it shows no
    /// question: the grant stays a command, and its notice still names it.
    pub fn set_trust_grant(
        &mut self,
        grant: impl Fn() -> Result<(), String> + Send + Sync + 'static,
    ) {
        self.trust_grant = Some(Arc::new(grant));
    }

    /// Share the background shell work the host's turns started.
    ///
    /// `/ps` lists it and `/stop` ends one. Both read the registry on the
    /// screen thread, so they work while a turn is waiting on the model.
    pub fn set_processes(&mut self, processes: Arc<Processes>) {
        self.processes = Some(processes);
    }

    /// Record that this session refuses every file-tool write.
    ///
    /// The status line names it, so the person can see the switch is on.
    pub fn set_writes(&mut self, writes: WriteAccess) {
        self.status.writes = writes;
    }

    /// Say which boundary shell commands run inside, for `/status` and the
    /// approval prompt. Changing it mid-session does not rebuild the agent.
    pub fn set_execution(&mut self, profile: niki_exec::Profile) {
        self.status.set_execution(profile);
    }

    /// Install the `[status_line]` program, which draws the footer.
    ///
    /// A blank program installs nothing, so the built-in status line stays.
    pub fn set_status_line(&mut self, program: Option<&str>, args: &[String]) {
        self.status_script = StatusScript::new(program, args);
    }

    /// The size the footer program is told about in `COLUMNS` and `LINES`.
    pub fn set_viewport(&mut self, columns: u16, lines: u16) {
        self.viewport = (columns, lines);
    }

    /// Let `/takes` start headless runs through `runner`.
    pub fn set_take_runner(&mut self, runner: crate::takes::TakeRunner) {
        self.take_runner = Some(runner);
    }

    /// Whether a `/takes` run is still going, so the loop polls it often.
    #[must_use]
    pub fn takes_running(&self) -> bool {
        self.takes
            .as_ref()
            .is_some_and(crate::takes::TakeSet::running)
    }

    /// Report takes that finished since the last poll; `true` when one did.
    pub fn poll_takes(&mut self) -> bool {
        let Some(set) = self.takes.as_mut() else {
            return false;
        };
        let finished = set.poll();
        if finished.is_empty() {
            return false;
        }
        let lines = set.lines();
        let all_done = !set.running();
        for number in finished {
            if let Some(line) = lines.get(number) {
                self.transcript.push_notice(line.clone());
            }
        }
        if all_done {
            self.transcript.push_notice(
                "every take finished: /takes diff <n> shows one, /takes keep <n> applies it, \
                 /takes drop removes them",
            );
        }
        true
    }

    /// Run the footer program when the state it describes has changed.
    ///
    /// One run per distinct state: the signature covers the turn, the mode, the
    /// write switch, the queue, the model, the branch, the directory and the
    /// context reading. A run still in flight is killed when a newer one
    /// starts, so the footer never shows an old state.
    pub fn sync_status_script(&mut self) {
        if self.status_script.is_none() {
            return;
        }
        let signature = self.status_script_signature_now();
        if self.status_script_signature.as_deref() == Some(signature.as_str()) {
            return;
        }
        let json = self.status_script_json();
        let (columns, lines) = self.viewport;
        if let Some(script) = self.status_script.as_mut() {
            script.request(&json, columns, lines);
        }
        self.status_script_signature = Some(signature);
    }

    /// Take the footer program's newest answer; true when the frame changed.
    pub fn poll_status_script(&mut self) -> bool {
        let Some(script) = self.status_script.as_mut() else {
            return false;
        };
        script.poll()
    }

    /// Whether the footer program has not answered its newest request yet.
    #[must_use]
    pub fn status_script_pending(&self) -> bool {
        self.status_script
            .as_ref()
            .is_some_and(StatusScript::is_pending)
    }

    /// The lines the footer program drew; empty means the built-in footer.
    #[must_use]
    pub fn status_script_lines(&self) -> &[String] {
        match &self.status_script {
            Some(script) => script.lines(),
            None => &[],
        }
    }

    /// What the state signature names, so a change starts one run.
    fn status_script_signature_now(&self) -> String {
        format!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            self.status.turn.label(),
            self.status.mode.label(),
            self.status.writes.label(),
            self.queued.len(),
            self.status.model,
            self.status.git_branch.as_deref().unwrap_or(""),
            self.status.cwd,
            self.session_id().unwrap_or(""),
            self.status
                .context
                .map_or(0, |context| context.estimated_tokens),
        )
    }

    /// The JSON the footer program reads on stdin, schema 1.
    ///
    /// A fact the session does not know is left out rather than sent as a
    /// null or a zero, so a script can tell "no branch" from "not known".
    #[must_use]
    pub fn status_script_json(&self) -> String {
        let mut root = serde_json::Map::new();
        root.insert("schema".to_owned(), serde_json::Value::from(1));
        let mut model = serde_json::Map::new();
        model.insert(
            "id".to_owned(),
            serde_json::Value::from(self.status.model.clone()),
        );
        if let Some((provider, _)) = self.status.model.split_once(':') {
            model.insert("provider".to_owned(), serde_json::Value::from(provider));
        }
        root.insert("model".to_owned(), serde_json::Value::Object(model));
        if let Some(id) = self.session_id() {
            let mut session = serde_json::Map::new();
            session.insert("id".to_owned(), serde_json::Value::from(id));
            root.insert("session".to_owned(), serde_json::Value::Object(session));
        }
        let mut workspace = serde_json::Map::new();
        workspace.insert(
            "cwd".to_owned(),
            serde_json::Value::from(self.status.cwd.clone()),
        );
        if let Some(branch) = &self.status.git_branch {
            workspace.insert(
                "git_branch".to_owned(),
                serde_json::Value::from(branch.clone()),
            );
        }
        root.insert("workspace".to_owned(), serde_json::Value::Object(workspace));
        let mut mode = serde_json::Map::new();
        mode.insert(
            "approval".to_owned(),
            serde_json::Value::from(self.status.mode.label()),
        );
        mode.insert(
            "writes".to_owned(),
            serde_json::Value::from(self.status.writes.label()),
        );
        root.insert("mode".to_owned(), serde_json::Value::Object(mode));
        root.insert(
            "turn".to_owned(),
            serde_json::json!({ "state": self.status.turn.label() }),
        );
        root.insert(
            "queue".to_owned(),
            serde_json::json!({ "length": self.queued.len() }),
        );
        if let (Some(context), Some(window)) = (self.status.context, self.status.context_window)
            && let Some(percent) = context_percentage(context.estimated_tokens, window)
        {
            root.insert(
                "context".to_owned(),
                serde_json::json!({
                    "window_size": window,
                    "used_percentage": percent,
                }),
            );
        }
        root.insert(
            "version".to_owned(),
            serde_json::Value::from(env!("CARGO_PKG_VERSION")),
        );
        serde_json::Value::Object(root).to_string()
    }

    /// Ask whether this workspace may load its own hooks, skills and
    /// instruction files.
    ///
    /// The question is put once, at startup, and only for a workspace that has
    /// project content and no grant. Declining leaves nothing behind, so the
    /// next launch asks again.
    pub fn prompt_trust(&mut self, workspace: impl Into<PathBuf>) {
        self.modal = Some(Modal::Trust(TrustModal::new(workspace)));
    }

    /// Save turns and resume earlier ones through this store.
    ///
    /// A session row is created immediately, so quitting before the first turn
    /// still leaves a session `/resume` can show.
    pub fn attach_sessions(&mut self, store: SessionStore) {
        self.sessions = Some(store);
        self.new_session();
    }

    /// The conversation as plain text for the terminal's own scrollback, once
    /// the full-screen view is gone.
    ///
    /// Prompts and answers are kept whole and wrapped to `width`; a tool call,
    /// its result, a failure and a turn's closing line are one line each;
    /// notices are left out. At most `max_lines` lines are kept, newest last,
    /// and a saved session ends with how to reopen it. `None` when nothing was
    /// said.
    #[must_use]
    pub fn exit_record(&self, width: usize, max_lines: usize) -> Option<String> {
        if !self.transcript.has_conversation() {
            return None;
        }
        let width = width.clamp(20, 200);
        let marks = self.marks();
        let one_line = |text: &str| -> String {
            let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let mut out = String::new();
            for character in flat.chars() {
                if niki_render::display_width(&out) + 2 > width {
                    out.push('…');
                    break;
                }
                out.push(character);
            }
            out
        };
        let wrapped = |lines: &mut Vec<String>, marker: &str, text: &str| {
            let indent = " ".repeat(niki_render::display_width(marker) + 1);
            let inner = width.saturating_sub(indent.len()).max(10);
            for (index, chunk) in niki_render::wrap(text, inner).into_iter().enumerate() {
                if index == 0 {
                    lines.push(format!("{marker} {chunk}"));
                } else {
                    lines.push(format!("{indent}{chunk}"));
                }
            }
        };
        let mut lines: Vec<String> = Vec::new();
        for row in self.transcript.rows() {
            let title = row.title.as_deref().unwrap_or("");
            match row.kind {
                RowKind::User => {
                    if !lines.is_empty() {
                        lines.push(String::new());
                    }
                    wrapped(&mut lines, marks.user, &row.text);
                }
                RowKind::Assistant => wrapped(&mut lines, marks.assistant, row.text.trim()),
                RowKind::ToolCall => {
                    lines.push(one_line(&format!("{} {title} {}", marks.tool, row.text)));
                }
                RowKind::ToolResult => {
                    let first = row.text.lines().next().unwrap_or("");
                    lines.push(one_line(&format!("  {} {title} {first}", marks.ok)));
                }
                RowKind::Error => {
                    let first = row.text.lines().next().unwrap_or("");
                    lines.push(one_line(&format!("  {} {title} {first}", marks.failed)));
                }
                RowKind::Diff => lines.push(one_line(&format!("  diff {title}"))),
                RowKind::Summary | RowKind::SummaryFailed => lines.push(one_line(&row.text)),
                RowKind::Notice => {}
            }
        }
        if lines.len() > max_lines {
            let dropped = lines.len() - max_lines;
            lines.drain(..dropped);
            lines.insert(0, format!("… {}", plural(dropped, "earlier line")));
        }
        if let (true, Some(id)) = (self.saved_turn, self.session_id()) {
            lines.push(String::new());
            lines.push("this session is saved; to return to it, run niki and type:".to_owned());
            lines.push(format!("  /resume {id}"));
        }
        Some(lines.join("\n") + "\n")
    }

    /// The session the screen is writing to, when the host opened a store.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(SessionId::as_str)
    }

    /// The name a review summary gives this session.
    ///
    /// The stored title wins, then the first prompt's first non-empty line,
    /// and only then the session id. The fallback keeps the summary readable
    /// when the host never opened a store.
    #[must_use]
    pub fn review_title(&self) -> String {
        if let (Some(session), Some(store)) = (&self.session, &self.sessions) {
            if let Ok(Some(summary)) = store.find(session.as_str()) {
                if let Some(title) = summary
                    .title
                    .as_deref()
                    .map(str::trim)
                    .filter(|title| !title.is_empty())
                {
                    return title.to_owned();
                }
                if let Some(first) = summary.first_prompt.as_deref() {
                    if let Some(line) = first.lines().map(str::trim).find(|line| !line.is_empty()) {
                        return line.chars().take(80).collect();
                    }
                }
            }
            return format!(
                "session {}",
                &session.as_str()[..session.as_str().len().min(8)]
            );
        }
        "untitled session".to_owned()
    }

    /// Tell the status card where the session store writes.
    ///
    /// The host opens the database, so it owns the path. A host that never
    /// calls this leaves the card printing `unknown` for that line.
    pub fn set_session_file(&mut self, path: impl Into<PathBuf>) {
        self.session_file = Some(path.into());
    }

    /// The tool names `/tools` lists.
    pub fn set_tools(&mut self, tools: Vec<String>) {
        self.tools = tools;
    }

    /// Read and append the prompt history at this file from now on.
    ///
    /// The screen starts with none so a test never touches the person's file;
    /// the event loop attaches the one under `$NIKI_HOME` at startup.
    pub fn attach_history(&mut self, history: History) {
        self.history = history;
    }

    /// Give the command list the counts it ranks by.
    pub fn attach_usage(&mut self, usage: CommandUsage) {
        self.usage = usage;
    }

    /// The command usage this launch has counted.
    #[must_use]
    pub fn usage(&self) -> &CommandUsage {
        &self.usage
    }

    /// The prompt history, newest last.
    #[must_use]
    pub fn history(&self) -> &History {
        &self.history
    }

    /// Allow or refuse `Ctrl+Y`, which a test uses in place of the environment.
    pub fn set_clipboard(&mut self, enabled: bool) {
        self.clipboard = enabled;
    }

    /// Give `!` lines the shell allow-list the agent was built with.
    pub fn set_allow_list(&mut self, allow: AllowList) {
        self.allow = allow;
    }

    /// Say whether the host can put a `!` command's question to the person.
    ///
    /// Without an approver such a command is refused, as a headless shell call
    /// is, rather than waiting for an answer nobody can give.
    pub fn set_approver(&mut self, available: bool) {
        self.approver = available;
    }

    /// The prompts waiting for the turn in flight to end, oldest first.
    #[must_use]
    pub fn queued(&self) -> &VecDeque<String> {
        &self.queued
    }

    /// The command list under the composer, when one is open.
    #[must_use]
    pub fn completion(&self) -> Option<&Completion> {
        self.completion.as_ref()
    }

    /// Insert pasted text literally.
    ///
    /// A bracketed paste is text, not keys: newlines and colons stay in the
    /// draft and only Enter sends it. While a modal is open the modal owns the
    /// keyboard, so the paste is dropped rather than reaching the composer.
    ///
    /// A paste too long to read in the composer collapses to a numbered chip,
    /// `[pasted #1, 42 lines]`. The text is kept whole and is put back when the
    /// draft is sent, so a twenty-thousand-character paste never becomes
    /// twenty-thousand characters of composer row.
    pub fn handle_paste(&mut self, text: &str) {
        if self.modal.is_some() || self.transcript_overlay.is_some() {
            return;
        }
        // A dragged file arrives as its path in a paste. When every line names
        // an image, attach them; anything else stays text.
        if let Some(images) = image_paths(text) {
            for image in images {
                self.attach(image);
            }
            self.history.reset();
            self.refresh_completion();
            return;
        }
        if text.chars().count() > PASTE_LIMIT_CHARS || text.lines().count() > PASTE_LIMIT_LINES {
            self.pastes.push(text.to_owned());
            let chip = paste_chip(self.pastes.len(), text);
            self.composer.insert_str(&chip);
        } else {
            self.composer.insert_str(text);
        }
        self.history.reset();
        self.refresh_completion();
    }

    /// Attach one image and put its chip where the caret is.
    fn attach(&mut self, image: Image) {
        if self.images.len() >= attach::MAX_IMAGES {
            self.transcript.push_notice(format!(
                "a prompt carries at most {} images",
                attach::MAX_IMAGES
            ));
            return;
        }
        self.attach_serial += 1;
        let number = self.attach_serial;
        let chip = image_chip(number, &image.name);
        self.composer.insert_str(&chip);
        self.history.reset();
        self.refresh_completion();
        self.images.push(Attached { number, image });
    }

    /// Read the clipboard and attach what it holds, or say what to do instead.
    fn paste_image(&mut self) {
        match attach::clipboard_image() {
            Ok(bytes) => match Image::from_bytes("clipboard", bytes) {
                Ok(image) => self.attach(image),
                Err(error) => self.transcript.push_notice(error.to_string()),
            },
            Err(error) => self.transcript.push_notice(error.to_string()),
        }
    }

    /// The images whose chip still sits in the draft, handed over and forgotten.
    ///
    /// A chip edited away drops its image, so what is sent is what the person
    /// can read. A chip that survives stays in the text as a label beside the
    /// bytes it names.
    fn take_images(&mut self, text: &str) -> Vec<Image> {
        let attached = std::mem::take(&mut self.images);
        let mut kept = Vec::new();
        for entry in attached {
            if text.contains(&image_chip(entry.number, &entry.image.name)) {
                kept.push(entry.image);
            }
        }
        kept
    }

    /// One line describing every attachment, or `None` when there are none.
    #[must_use]
    pub fn attachment_line(&self) -> Option<String> {
        if self.images.is_empty() {
            return None;
        }
        let parts: Vec<String> = self
            .images
            .iter()
            .map(|entry| {
                let image = &entry.image;
                format!(
                    "{}  {}×{} {}  {}",
                    image.name,
                    image.width,
                    image.height,
                    image.media_type.extension(),
                    human_bytes(image.byte_size())
                )
            })
            .collect();
        Some(parts.join("  ·  "))
    }

    /// Rows the attachment line needs above the composer.
    #[must_use]
    pub fn attachment_height(&self) -> u16 {
        u16::from(!self.images.is_empty())
    }

    /// Switch the marker registry.
    pub fn set_glyphs(&mut self, glyphs: GlyphMode) {
        self.glyphs = glyphs;
    }

    /// Switch animation on or off.
    pub fn set_motion(&mut self, motion: Motion) {
        self.motion = motion;
    }

    /// Switch the named effects on or off.
    pub fn set_effects(&mut self, effects: Effects) {
        self.effects = effects;
    }

    /// The markers to draw with.
    #[must_use]
    pub fn marks(&self) -> Glyphs {
        Glyphs::for_ascii(self.glyphs.is_ascii())
    }

    /// The separator between status fields, in a character the terminal can
    /// draw.
    #[must_use]
    pub fn separator(&self) -> &'static str {
        if self.glyphs.is_ascii() {
            " | "
        } else {
            " · "
        }
    }

    /// The status bar's state line: what the session is, with the queue depth
    /// when one is waiting.
    ///
    /// Counts live on [`Self::accounting_line`] instead, so the directory never
    /// scrolls off a long session.
    #[must_use]
    pub fn status_line(&self) -> String {
        // While a turn runs the live row above the composer already carries the
        // spinner and the state word; repeating them here would say "working"
        // twice, one line apart.
        let line = if self.status.turn == TurnState::Working {
            self.status.context_line(self.separator())
        } else {
            self.status.state_line(self.separator(), self.spinner())
        };
        if self.queued.is_empty() {
            line
        } else {
            format!("{line}{}queued {}", self.separator(), self.queued.len())
        }
    }

    /// The context and token accounting, once the agent has reported any.
    #[must_use]
    pub fn accounting_line(&self) -> Option<String> {
        self.status.accounting(self.separator())
    }

    /// Start the clock the first time a busy turn is drawn, and clear it once
    /// the turn ends.
    ///
    /// Called from the draw path so every transition — submit, steer, approve,
    /// cancel, fail — is covered without each one having to remember.
    pub fn sync_turn_clock(&mut self) {
        if !self.status.turn.is_busy() {
            self.turn_clock = None;
        } else if self.turn_clock.is_none() {
            self.turn_clock = Some(Instant::now());
        }
    }

    /// The live row above the composer while a turn runs.
    ///
    /// An elapsed clock is the difference between "something is happening" and
    /// "something happened two hundred seconds ago and may be wedged". The
    /// interrupt key is named here rather than only in the key list because
    /// this is the moment a person looks for it.
    #[must_use]
    pub fn working_line(&self) -> Option<String> {
        let started = self
            .turn_clock
            .filter(|_| self.status.turn == TurnState::Working)?;
        let elapsed = Instant::now().saturating_duration_since(started);
        Some(format!(
            "{} Working ({}{}esc to interrupt)",
            self.activity_glyph(),
            crate::status::format_elapsed(elapsed),
            self.separator()
        ))
    }

    /// Whether anything real has happened: a prompt, a turn, or a token count.
    ///
    /// A notice — a trust warning, a theme change — is not a start.
    #[must_use]
    pub fn started(&self) -> bool {
        self.transcript.has_conversation()
            || self.status.turn != TurnState::Idle
            || self.status.tokens != Usage::default()
    }

    /// The key hints for the footer's second line, shortened to fit `width`.
    ///
    /// The list runs most useful first, so a narrow terminal keeps `/` and `?`
    /// and drops the rest rather than clipping one in half.
    #[must_use]
    pub fn hints(&self, width: usize) -> String {
        let mut items: Vec<(String, &'static str)> = Vec::with_capacity(6);
        // What is waiting behind the running turn is the most useful thing the
        // footer can name, so it comes first and survives a narrow width.
        if !self.queued.is_empty() {
            items.push(("↑".to_owned(), "takes one back"));
        }
        items.push(("/".to_owned(), "commands"));
        let chord = |action: Action| self.keymap.binding_for(action).map(chord_label);
        if let Some(chord) = chord(Action::Help) {
            items.push((chord, "keys"));
        }
        if let Some(chord) = chord(Action::Workspace) {
            items.push((chord, "workspace"));
        }
        if self.workspace.open {
            if let Some(chord) = chord(Action::FocusNext) {
                items.push((chord, "focus"));
            }
            if self.workspace.focus == Pane::Inspector
                && self.workspace.inspector_open
                && self.composer.is_empty()
            {
                items.push(("enter".to_owned(), "actions"));
            }
        }
        if let Some(chord) = chord(Action::Transcript) {
            items.push((chord, "transcript"));
        }
        if let Some(chord) = chord(Action::Quit) {
            items.push((chord, "quit"));
        }
        let separator = self.separator();
        let mut line = String::new();
        for (index, (key, action)) in items.iter().enumerate() {
            let hint = format!("{key} {action}");
            let candidate = if index == 0 {
                hint
            } else {
                format!("{line}{separator}{hint}")
            };
            if niki_render::display_width(&candidate) > width {
                break;
            }
            line = candidate;
        }
        line
    }

    /// The spinner frame, if one may animate.
    ///
    /// Reduced motion answers a static `◌` rather than nothing: the turn is
    /// still visibly working. With the `progress` effect off there is no
    /// glyph at all, and the state word alone carries the information.
    #[must_use]
    pub fn spinner(&self) -> Option<char> {
        self.spinner_at(Instant::now())
    }

    /// The spinner frame that belongs to `now`.
    ///
    /// A turn that has only just started draws no frame: a fast answer would
    /// otherwise flash one. The busy row itself appears at once, so the
    /// acknowledgement is never delayed.
    #[must_use]
    pub fn spinner_at(&self, now: Instant) -> Option<char> {
        if !self.status.turn.is_busy() || !self.effects.progress {
            return None;
        }
        if let Some(started) = self.turn_clock {
            if now.saturating_duration_since(started) < SPINNER_DELAY {
                return None;
            }
        }
        if !self.motion.allows_spinner() {
            return Some(if self.glyphs.is_ascii() {
                motion::RESTING_ASCII
            } else {
                motion::RESTING_UNICODE
            });
        }
        let frames: &[char] = if self.glyphs.is_ascii() {
            &motion::ASCII_LOADING
        } else {
            &motion::UNICODE_LOADING
        };
        frames.get(self.spinner % frames.len()).copied()
    }

    /// The marker on a tool call that is still running.
    ///
    /// Without motion or without the `shimmer` effect it stays on the first
    /// frame, so a long step is still marked as alive rather than frozen.
    #[must_use]
    pub fn activity_glyph(&self) -> char {
        let frames = if self.glyphs.is_ascii() {
            motion::ACTIVITY_ASCII
        } else {
            motion::ACTIVITY_UNICODE
        };
        if !self.effects.shimmer || !self.motion.allows_spinner() {
            return frames[0];
        }
        frames[(self.spinner / motion::ACTIVITY_TICKS) % frames.len()]
    }

    /// Advance the spinner; the screen calls this on every idle tick.
    pub fn tick(&mut self) {
        self.spinner = self.spinner.wrapping_add(1);
    }

    /// The terminal window title: the project, then what the turn is doing.
    ///
    /// A terminal the person is not looking at still says whether the turn is
    /// working, and while it waits for an answer the marker blinks every half
    /// second. Reduced motion or the `title` effect off makes it static; ASCII
    /// mode uses ` - ` and `*`/`o`. Control characters are stripped so a path
    /// cannot inject a terminal escape.
    #[must_use]
    pub fn title(&self) -> String {
        let project = Path::new(&self.status.cwd)
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| !name.is_empty())
            .unwrap_or("niki");
        let separator = if self.glyphs.is_ascii() {
            " - "
        } else {
            " — "
        };
        let (state, marker) = match self.status.turn {
            TurnState::Idle => ("idle", None),
            TurnState::Working => ("working", None),
            TurnState::Waiting => {
                let (on, off) = if self.glyphs.is_ascii() {
                    ('*', 'o')
                } else {
                    ('●', '○')
                };
                let lit = !self.motion.allows_spinner() || (self.spinner / 5) % 2 == 0;
                ("needs you", Some(if lit { on } else { off }))
            }
            TurnState::Cancelled => ("cancelled", None),
            TurnState::Failed => ("failed", None),
        };
        let title = match marker {
            Some(marker) => format!("{marker} {project}{separator}{state}"),
            None => format!("{project}{separator}{state}"),
        };
        title
            .chars()
            .filter(|character| !character.is_control())
            .collect()
    }

    /// Rows the composer block needs: its text plus the rule above it.
    #[must_use]
    pub fn composer_height(&self) -> u16 {
        let lines = u16::try_from(self.composer.line_count()).unwrap_or(u16::MAX);
        lines.clamp(1, MAX_COMPOSER_LINES) + 1
    }

    /// Rows the command list needs under the composer: one per match and one
    /// for the highlighted command's description.
    #[must_use]
    pub fn completion_height(&self) -> u16 {
        match &self.completion {
            Some(completion) => {
                let rows = completion.commands().len() + 1;
                u16::try_from(rows).unwrap_or(u16::MAX)
            }
            None => 0,
        }
    }

    /// Handle one key press.
    ///
    /// The composer owns the keys a person typing expects — characters,
    /// arrows, Home and End, Enter to send and Esc to clear — so the transcript
    /// is scrolled with PageUp, PageDown and the mouse wheel instead. The
    /// command list and the prompt history take the arrows while each is open.
    pub fn handle_key(&mut self, key: KeyEvent) -> Option<Command> {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        // The cancel and quit chords are fixed: matched here, before any modal
        // or overlay, so a `[keys]` entry can neither move them nor hide them.
        if control {
            let action = match key.code {
                KeyCode::Char('c') => Some(Action::Cancel),
                KeyCode::Char('d') => Some(Action::Quit),
                _ => None,
            };
            if let Some(action) = action {
                return self.perform_action(action);
            }
        }
        // On the rail, Ctrl+X folds an attention marker; on the processes
        // pane the same chord stops the selected process.
        if control
            && key.code == KeyCode::Char('x')
            && self.workspace.open
            && self.workspace.focus == Pane::Rail
        {
            self.dismiss_attention();
            return None;
        }
        if self.modal.is_some() {
            return self.modal_key(key);
        }
        if self.transcript_overlay.is_some() {
            let stays = self
                .transcript_overlay
                .as_mut()
                .is_some_and(|overlay| overlay.handle_key(key));
            if !stays {
                self.transcript_overlay = None;
            }
            return None;
        }
        // While the workspace is open and the composer is empty, the arrows
        // move the pane cursor rather than the prompt history: a person
        // reviewing rows must not overwrite a draft or recall an old prompt.
        if self.workspace.open
            && self.composer.is_empty()
            && self.completion.is_none()
            && key.modifiers.is_empty()
            && matches!(key.code, KeyCode::Up | KeyCode::Down)
        {
            self.workspace_move(if key.code == KeyCode::Up { -1 } else { 1 });
            return None;
        }
        let command = if let Some(action) = self.keymap.action_for(key) {
            self.perform_action(action)
        } else {
            match key.code {
                KeyCode::Enter => self.enter(key.modifiers),
                KeyCode::Esc => self.escape(),
                KeyCode::Tab if !key.modifiers.contains(KeyModifiers::SHIFT) => self.tab(),
                KeyCode::Backspace => {
                    self.composer.backspace();
                    self.history.reset();
                    None
                }
                KeyCode::Delete => {
                    self.composer.delete();
                    self.history.reset();
                    None
                }
                KeyCode::Left => {
                    self.composer.left();
                    self.history.reset();
                    None
                }
                KeyCode::Right => {
                    self.composer.right();
                    self.history.reset();
                    None
                }
                KeyCode::Up => {
                    self.up();
                    None
                }
                KeyCode::Down => {
                    self.down();
                    None
                }
                KeyCode::Home => {
                    self.composer.home();
                    self.history.reset();
                    None
                }
                KeyCode::End => {
                    self.composer.end();
                    self.history.reset();
                    None
                }
                KeyCode::PageUp => {
                    let step = -(self.page.saturating_sub(1).max(1) as isize);
                    if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Checks
                    {
                        self.scroll_checks(step);
                    } else if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Processes
                    {
                        self.scroll_processes(step);
                    } else if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Changes
                    {
                        self.scroll_inspector(step);
                    } else {
                        self.scroll.up(self.page.saturating_sub(1).max(1));
                    }
                    None
                }
                KeyCode::PageDown => {
                    let step = self.page.saturating_sub(1).max(1) as isize;
                    if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Checks
                    {
                        self.scroll_checks(step);
                    } else if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Processes
                    {
                        self.scroll_processes(step);
                    } else if self.workspace.focus == Pane::Inspector
                        && self.workspace.inspector == Inspector::Changes
                    {
                        self.scroll_inspector(step);
                    } else {
                        self.scroll.down(self.page.saturating_sub(1).max(1));
                    }
                    None
                }
                KeyCode::Char(character) if control && character.eq_ignore_ascii_case(&'z') => {
                    let redo = character == 'Z' || key.modifiers.contains(KeyModifiers::SHIFT);
                    let changed = if redo {
                        self.composer.redo()
                    } else {
                        self.composer.undo()
                    };
                    self.history.reset();
                    if !changed {
                        self.transcript.push_notice(if redo {
                            "nothing to redo"
                        } else {
                            "nothing to undo"
                        });
                    }
                    None
                }
                KeyCode::Char('z') if key.modifiers.contains(KeyModifiers::ALT) => {
                    if !self.composer.redo() {
                        self.transcript.push_notice("nothing to redo");
                    }
                    self.history.reset();
                    None
                }
                KeyCode::Char('?') if self.composer.is_empty() => {
                    self.open_help();
                    None
                }
                KeyCode::Char(character)
                    if !control && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.composer.insert_char(character);
                    self.history.reset();
                    None
                }
                _ => None,
            }
        };
        self.refresh_completion();
        command
    }

    /// Run one action from the key table, returning what the host must do.
    fn perform_action(&mut self, action: Action) -> Option<Command> {
        match action {
            Action::Cancel => {
                self.cancel();
                Some(Command::Cancel)
            }
            Action::Quit => {
                self.queued.clear();
                Some(Command::Quit)
            }
            Action::NewSession => self.clear_session("/new"),
            Action::SessionBrowser => {
                self.open_threads();
                None
            }
            Action::Transcript => {
                self.open_transcript();
                None
            }
            Action::CopyAnswer => self.copy(),
            Action::ToggleToolOutput => {
                self.toggle_tools();
                None
            }
            Action::OpenEditor => Some(Command::EditPrompt),
            Action::Help => {
                self.open_help();
                None
            }
            Action::ToggleAutoApprove => {
                let mode = self.status.mode.cycle();
                self.status.mode = mode;
                Some(Command::Mode(mode))
            }
            Action::AttachImage => {
                self.paste_image();
                None
            }
            Action::CommandPalette => {
                self.open_palette();
                None
            }
            Action::Workspace => {
                self.toggle_workspace();
                None
            }
            Action::FocusNext => {
                self.focus_next_pane();
                None
            }
            Action::Inspect => {
                self.inspect_selected();
                None
            }
            Action::Pin => {
                self.pin_selected();
                None
            }
            Action::AttachEvidence => {
                self.attach_selected();
                None
            }
            Action::Changes => {
                self.inspect_changes();
                None
            }
            Action::Scope => {
                self.cycle_scope();
                None
            }
            Action::Maximize => {
                self.maximize_inspector();
                None
            }
            Action::Checks => {
                self.open_checks();
                None
            }
            Action::Processes => {
                self.open_processes();
                None
            }
            Action::StopProcess => {
                self.stop_selected_process();
                None
            }
            Action::Back => {
                if self.workspace.back() {
                    None
                } else {
                    self.escape()
                }
            }
            _ => None,
        }
    }

    /// Switch palette by name, or to the next one when no name is given.
    pub fn theme(&mut self, name: Option<&str>) {
        match name {
            Some(name) => match palette(name) {
                Some(found) => {
                    self.palette = found;
                    self.transcript
                        .push_notice(format!("theme: {}", found.title));
                }
                None => {
                    let names: Vec<&str> = PALETTES.iter().map(|entry| entry.name).collect();
                    self.transcript.push_notice(format!(
                        "there is no {name} theme; try {}",
                        names.join(", ")
                    ));
                }
            },
            None => {
                let next = next_palette(self.palette.name);
                self.palette = next;
                self.transcript
                    .push_notice(format!("theme: {}", next.title));
            }
        }
    }

    /// Print the discovered skills into the transcript.
    ///
    /// One row per skill, with the description and the path to read: the same
    /// three things the model is given, so a person can tell why the model
    /// reached for a skill and where its instructions live.
    fn show_skills(&mut self) {
        if self.skills.is_empty() {
            self.transcript
                .push_notice("no skills found; add one at .niki/skills/<name>/SKILL.md");
            return;
        }
        for skill in self.skills.list() {
            self.transcript.push_notice(format!(
                "{}: {}\n  {}",
                skill.name(),
                skill.description(),
                skill.location()
            ));
        }
        for warning in self.skills.warnings() {
            self.transcript.push_notice(format!("skipped: {warning}"));
        }
    }

    /// Move the transcript one wheel notch, away from the newest line or back
    /// towards it. While the whole transcript is open, the wheel moves it.
    pub fn wheel(&mut self, up: bool) {
        if let Some(overlay) = self.transcript_overlay.as_mut() {
            if up {
                overlay.scroll_up(WHEEL_LINES);
            } else {
                overlay.scroll_down(WHEEL_LINES);
            }
            return;
        }
        if up {
            self.scroll.up(WHEEL_LINES);
        } else {
            self.scroll.down(WHEEL_LINES);
        }
    }

    /// Open the keymap overlay.
    pub fn open_help(&mut self) {
        self.modal = Some(Modal::Help(HelpOverlay::with_bindings(
            self.keymap().bindings(),
        )));
    }

    /// Open the status card, or close it when it is already open.
    ///
    /// The card is read-only: opening it sends nothing to the model and writes
    /// no transcript row.
    pub fn open_status(&mut self) {
        if matches!(self.modal, Some(Modal::Status(_))) {
            self.modal = None;
            return;
        }
        self.modal = Some(Modal::Status(StatusCard::new(self.status_fields())));
    }

    /// The status card's labelled lines, read from the state the screen holds.
    fn status_fields(&self) -> Vec<StatusField> {
        let spec = &self.status.model;
        let provider = spec
            .split_once(':')
            .map_or(spec.as_str(), |(provider, _)| provider);
        let mut fields = vec![
            StatusField::new("model", spec.clone()),
            StatusField::new("provider", provider),
            StatusField::new("mode", self.status.mode.label()),
            StatusField::new("session", self.session_label()),
            StatusField::new("session file", self.session_file_label()),
            StatusField::new("workspace", self.status.cwd.clone()),
            StatusField::new("execution", self.execution_label()),
            StatusField::new("tokens", self.tokens_label()),
            StatusField::new("skills", self.skills.list().len().to_string()),
        ];
        let mcp = self.mcp_tool_count();
        if mcp > 0 {
            fields.push(StatusField::new("mcp tools", mcp.to_string()));
        }
        fields.push(StatusField::new(
            "client",
            format!("niki {}", env!("CARGO_PKG_VERSION")),
        ));
        fields
    }

    /// The boundary shell commands run inside, and what it does not cover.
    fn execution_label(&self) -> String {
        match self.status.execution {
            niki_exec::Profile::Host => "host (policy only)".to_owned(),
            niki_exec::Profile::Restricted => {
                "restricted shell (hooks and MCP servers stay on the host)".to_owned()
            }
        }
    }

    fn session_label(&self) -> String {
        let Some(id) = &self.session else {
            return "not saved".to_owned();
        };
        if self.saved_turn {
            id.as_str().to_owned()
        } else {
            format!("{} new", id.as_str())
        }
    }

    fn session_file_label(&self) -> String {
        self.session_file
            .as_ref()
            .map_or_else(|| "unknown".to_owned(), |path| path.display().to_string())
    }

    fn tokens_label(&self) -> String {
        let Some(report) = self.status.context else {
            return "not measured yet".to_owned();
        };
        let used = format_tokens(u64::try_from(report.estimated_tokens).unwrap_or(u64::MAX));
        match self.status.context_window {
            Some(window) if window > 0 => {
                let limit = format_tokens(u64::try_from(window).unwrap_or(u64::MAX));
                match context_percentage(report.estimated_tokens, window) {
                    Some(percent) => format!("{used} / {limit} ({percent}%)"),
                    None => format!("{used} / {limit}"),
                }
            }
            _ => format!("{used} / unknown"),
        }
    }

    fn mcp_tool_count(&self) -> usize {
        self.tools
            .iter()
            .filter(|name| name.starts_with("mcp__"))
            .count()
    }

    /// Open the whole conversation, starting at its newest line.
    pub fn open_transcript(&mut self) {
        self.transcript_overlay = Some(TranscriptOverlay::new());
    }

    /// Whether the transcript draws every tool row.
    #[must_use]
    pub fn tools_expanded(&self) -> bool {
        self.tools_expanded
    }

    /// Show every tool row, or go back to the newest few of each run.
    ///
    /// Collapsing loses nothing: the rows are still in the transcript and
    /// `Ctrl+T` opens the whole conversation.
    pub fn toggle_tools(&mut self) {
        self.tools_expanded = !self.tools_expanded;
        let notice = if self.tools_expanded {
            "showing every tool call"
        } else {
            "collapsing long tool runs; ctrl+e shows all"
        };
        self.transcript.push_notice(notice);
        self.scroll.reset();
    }

    /// Open the model picker over the configured models.
    pub fn open_models(&mut self) {
        self.modal = Some(Modal::Models(self.models.clone()));
    }

    /// Open the session browser over the live sessions the store holds.
    ///
    /// The rows come from the same listing `/resume` prints, so choosing one
    /// takes the same path `/resume <id>` does. Archived sessions are left
    /// out; an archived id still opens through `/resume <id>`.
    pub fn open_threads(&mut self) {
        if self.refuse_while_busy("/threads") {
            return;
        }
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return;
        };
        let summaries = match store.list_active() {
            Ok(summaries) => summaries,
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not list the sessions: {error}"));
                return;
            }
        };
        if summaries.is_empty() {
            self.transcript.push_notice("no sessions are saved yet");
            return;
        }
        let entries = summaries.iter().map(thread_entry).collect();
        self.modal = Some(Modal::Threads(ThreadPicker::new(entries)));
    }

    /// `/park [name]`: keep the composer on the draft shelf.
    ///
    /// The name defaults to the first line, shortened to fit a row. Parking
    /// writes only to the local store, so it is safe during a running turn and
    /// never sends anything. The text and images are passed in because the
    /// command line has already cleared the composer by the time it dispatches.
    pub fn park_draft(&mut self, name: Option<&str>, text: &str, cursor: usize, images: &[Image]) {
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no session store is open; the draft was not parked");
            return;
        };
        if text.trim().is_empty() && images.is_empty() {
            self.transcript
                .push_notice("nothing to park: the composer is empty");
            return;
        }
        let name = name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| draft_name(text));
        match store.park_draft(Path::new(&self.status.cwd), &name, text, cursor, images) {
            Ok(_) => {
                self.transcript.push_notice(format!(
                    "parked `{name}` with {} image(s); /drafts recalls it",
                    images.len()
                ));
            }
            Err(error) => self
                .transcript
                .push_notice(format!("could not park `{name}`: {error}")),
        }
    }

    /// `/drafts`: list the parked drafts for this workspace.
    pub fn open_drafts(&mut self) {
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no session store is open; drafts are unavailable");
            return;
        };
        let drafts = match store.drafts(Path::new(&self.status.cwd)) {
            Ok(drafts) => drafts,
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not list the drafts: {error}"));
                return;
            }
        };
        if drafts.is_empty() {
            self.transcript
                .push_notice("no drafts are parked yet; /park saves the composer");
            return;
        }
        let entries = drafts
            .iter()
            .map(|draft| DraftEntry::new(draft.id, &draft.name, &draft.text, draft.images.len()))
            .collect();
        self.modal = Some(Modal::Drafts(DraftPicker::new(entries)));
    }

    /// `/recipe`: keep an instruction and the command that checks it.
    ///
    /// A recipe belongs to one workspace root. Run with no argument from the
    /// palette, a non-empty composer is saved under its first line; with an
    /// empty composer the command lists what is saved. `save` reads the
    /// composer and leaves it alone; `recall` fills an empty composer and
    /// prints the saved verification command without running it, because a
    /// command still needs the normal approval flow. Nothing here calls a
    /// model.
    pub fn recipe(&mut self, target: Option<&str>) {
        enum RecipeAction {
            List,
            Save(String),
            Delete(String),
            Recall(String),
        }
        let action = match target.map(str::trim).filter(|rest| !rest.is_empty()) {
            None => {
                let draft = self.composer.text().trim().to_owned();
                if draft.is_empty() {
                    RecipeAction::List
                } else {
                    RecipeAction::Save(draft_name(&draft))
                }
            }
            Some("list") => RecipeAction::List,
            Some(rest) => {
                if let Some(name) = rest.strip_prefix("save ") {
                    RecipeAction::Save(name.trim().to_owned())
                } else if rest == "save" {
                    RecipeAction::Save(String::new())
                } else if let Some(name) = rest
                    .strip_prefix("delete ")
                    .or_else(|| rest.strip_prefix("rm "))
                {
                    RecipeAction::Delete(name.trim().to_owned())
                } else {
                    RecipeAction::Recall(rest.to_owned())
                }
            }
        };
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no session store is open; exercises are unavailable");
            return;
        };
        let root = Path::new(&self.status.cwd).to_path_buf();
        match action {
            RecipeAction::List => {
                let recipes = match store.recipes(&root) {
                    Ok(recipes) => recipes,
                    Err(error) => {
                        self.transcript
                            .push_notice(format!("could not list the exercises: {error}"));
                        return;
                    }
                };
                if recipes.is_empty() {
                    self.transcript.push_notice(
                        "no exercises saved here; /recipe save <name> keeps the draft and its last check",
                    );
                    return;
                }
                for recipe in recipes {
                    self.transcript.push_notice(format!(
                        "exercise `{}` · {}",
                        recipe.name,
                        recipe.instruction.lines().next().unwrap_or_default()
                    ));
                    self.transcript
                        .push_notice(match recipe.command.as_deref() {
                            Some(command) => format!("  verification: {command}"),
                            None => "  no verification command recorded".to_owned(),
                        });
                }
            }
            RecipeAction::Save(name) => {
                let instruction = self.composer.text().trim().to_owned();
                if instruction.is_empty() {
                    self.transcript
                        .push_notice("nothing to save: the composer is empty");
                    return;
                }
                let name = if name.is_empty() {
                    draft_name(&instruction)
                } else {
                    name
                };
                let command = self.checks.last().map(|check| check.command.clone());
                match store.save_recipe(&root, &name, &instruction, command.as_deref()) {
                    Ok(_) => self.transcript.push_notice(match &command {
                        Some(command) => {
                            format!("saved `{name}` with its verification command: {command}")
                        }
                        None => format!(
                            "saved `{name}`; no check has run this session, so it has no verification command"
                        ),
                    }),
                    Err(error) => self
                        .transcript
                        .push_notice(format!("could not save `{name}`: {error}")),
                }
            }
            RecipeAction::Delete(name) => {
                if name.is_empty() {
                    self.transcript
                        .push_notice("name the exercise: /recipe delete <name>");
                    return;
                }
                match store.delete_recipe(&root, &name) {
                    Ok(true) => self
                        .transcript
                        .push_notice(format!("deleted `{name}`; the draft is untouched")),
                    Ok(false) => self.transcript.push_notice(format!(
                        "no exercise named `{name}` here; /recipe lists them"
                    )),
                    Err(error) => self
                        .transcript
                        .push_notice(format!("could not delete `{name}`: {error}")),
                }
            }
            RecipeAction::Recall(name) => {
                if !self.composer.text().trim().is_empty() {
                    self.transcript.push_notice(format!(
                        "the composer holds a draft; park or clear it before recalling `{name}`"
                    ));
                    return;
                }
                let recipe = match store.recipe(&root, &name) {
                    Ok(recipe) => recipe,
                    Err(error) => {
                        self.transcript
                            .push_notice(format!("could not read `{name}`: {error}"));
                        return;
                    }
                };
                let Some(recipe) = recipe else {
                    self.transcript.push_notice(format!(
                        "no exercise named `{name}` here; /recipe lists them"
                    ));
                    return;
                };
                self.composer.clear();
                self.composer.insert_str(&recipe.instruction);
                self.history.reset();
                self.refresh_completion();
                self.transcript.push_notice(format!(
                    "recalled `{}` · {}",
                    recipe.name,
                    plural(recipe.instruction.lines().count(), "line")
                ));
                self.transcript
                    .push_notice(match recipe.command.as_deref() {
                        Some(command) => format!(
                            "verification: {command} (preview only; nothing runs until you send it)"
                        ),
                        None => "no verification command was saved with this exercise".to_owned(),
                    });
            }
        }
    }

    /// Recall a parked draft: text, caret and the images it still has.
    fn recall_draft(&mut self, id: i64) {
        self.modal = None;
        let Some(store) = &self.sessions else {
            return;
        };
        let record = match store.draft(id) {
            Ok(Some(record)) => record,
            Ok(None) => {
                self.transcript.push_notice("that draft is no longer saved");
                return;
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not read the draft: {error}"));
                return;
            }
        };
        self.composer.restore_draft(&record.text, record.cursor);
        self.images.clear();
        self.attach_serial = 0;
        self.evidence.clear();
        if let Some(dir) = store.media_dir() {
            for saved in &record.images {
                if let Some(image) = SessionStore::image(&dir, saved) {
                    self.attach_serial += 1;
                    let number = self.attach_serial;
                    self.images.push(Attached { number, image });
                }
            }
        }
        let missing = record.images.len().saturating_sub(self.images.len());
        self.transcript.push_notice(if missing == 0 {
            format!(
                "recalled `{}`; ctrl+z restores the previous draft",
                record.name
            )
        } else {
            format!(
                "recalled `{}` with {missing} missing image(s); ctrl+z restores the previous draft",
                record.name
            )
        });
    }

    /// Rename one parked draft and reopen the shelf on the new label.
    fn rename_draft(&mut self, id: i64, name: &str) {
        let Some(store) = &self.sessions else {
            return;
        };
        match store.rename_draft(id, name) {
            Ok(true) => {
                self.transcript.push_notice(format!("renamed to `{name}`"));
                self.open_drafts();
            }
            Ok(false) => {
                self.modal = None;
                self.transcript.push_notice("that draft is no longer saved");
            }
            Err(error) => {
                self.modal = None;
                self.transcript
                    .push_notice(format!("could not rename the draft: {error}"));
            }
        }
    }

    /// Remove one parked draft and reopen the shelf on what is left.
    fn delete_draft(&mut self, id: i64) {
        let Some(store) = &self.sessions else {
            return;
        };
        match store.remove_draft(id) {
            Ok(true) => {
                self.transcript.push_notice("draft removed");
                self.open_drafts();
            }
            Ok(false) => {
                self.modal = None;
                self.transcript.push_notice("that draft is no longer saved");
            }
            Err(error) => {
                self.modal = None;
                self.transcript
                    .push_notice(format!("could not remove the draft: {error}"));
            }
        }
    }

    /// Open or close the workspace layout.
    ///
    /// Opening caches the live sessions the rail lists and puts the conversation
    /// cursor on the newest row. Nothing here changes the draft, the scroll
    /// anchor or the transcript; closing restores the classic screen exactly as
    /// it was.
    pub fn toggle_workspace(&mut self) {
        if self.workspace.open {
            self.workspace.close();
            return;
        }
        let rows = self.transcript.rows().len();
        self.workspace.open(rows);
        self.workspace.rail = self.rail_entries();
    }

    /// Whether the workspace layout is showing.
    #[must_use]
    pub fn workspace_open(&self) -> bool {
        self.workspace.open
    }

    /// The workspace layout's state, read-only.
    #[must_use]
    pub fn workspace(&self) -> &WorkspaceState {
        &self.workspace
    }

    /// The band the last draw measured.
    #[must_use]
    pub fn workspace_band(&self) -> Band {
        self.workspace.band
    }

    /// The sessions the rail lists, newest first.
    fn rail_entries(&self) -> Vec<RailEntry> {
        let Some(store) = &self.sessions else {
            return Vec::new();
        };
        let Ok(summaries) = store.list_active() else {
            return Vec::new();
        };
        let current = self.session_id();
        summaries
            .iter()
            .take(RESUME_LIMIT)
            .map(|summary| {
                let id = summary.id.as_str().to_owned();
                let live = current == Some(id.as_str());
                let mut state = if live {
                    match self.status.turn {
                        TurnState::Working => RailState::Working,
                        TurnState::Waiting => {
                            self.pending.as_ref().map_or(RailState::Working, |pending| {
                                RailState::Waiting(pending.command.clone())
                            })
                        }
                        TurnState::Failed => RailState::Failed,
                        TurnState::Cancelled => RailState::Cancelled,
                        TurnState::Idle => RailState::Saved,
                    }
                } else {
                    // Another session's live turn is not observable from this
                    // process; the journal is the only evidence.
                    match store.unfinished_calls(&summary.id) {
                        Ok(calls) => match calls.first().and_then(|call| call.call_id.clone()) {
                            Some(call) => RailState::Unfinished(call),
                            None => RailState::Saved,
                        },
                        Err(_) => RailState::Saved,
                    }
                };
                if let Some(key) = state.attention_key() {
                    if self.dismissed_attention.contains(&format!("{id}:{key}")) {
                        state = RailState::Hidden;
                    }
                }
                RailEntry {
                    id,
                    title: summary
                        .title
                        .clone()
                        .or_else(|| summary.first_prompt.clone())
                        .unwrap_or_else(|| "(empty session)".to_owned()),
                    cwd: summary.cwd.clone(),
                    state,
                }
            })
            .collect()
    }

    /// Move focus to the next workspace pane the band can show.
    pub fn focus_next_pane(&mut self) {
        if self.workspace.open {
            self.workspace.cycle_focus();
        }
    }

    /// Save the selection, pin, scroll and scope of the session being left.
    ///
    /// The in-memory copy serves switches inside this process; the store copy
    /// is what a restart reads. A failed write is reported once and never
    /// blocks the switch. The tree digest is left for [`Self::remember_for_exit`]:
    /// a rail switch must not wait on `git status`.
    pub(crate) fn remember_workspace(&mut self) {
        self.save_workspace(None);
    }

    /// Save the view one last time, with the digest a resume compares.
    ///
    /// Only the exit path pays for the two `git` calls; a crash before this
    /// point leaves the tree digest unset, so the resume stays silent rather
    /// than claiming the tree was unchanged.
    pub(crate) fn remember_for_exit(&mut self) {
        let tree = tree_stamp(&self.status.cwd);
        self.save_workspace(tree);
    }

    fn save_workspace(&mut self, tree: Option<String>) {
        let Some(id) = self.session_id().map(str::to_owned) else {
            return;
        };
        let snapshot = WorkspaceSnapshot {
            open: self.workspace.open,
            anchor: self.workspace.anchor.clone(),
            selected: self.workspace.selected,
            pinned: self.workspace.pinned,
            inspector: self.workspace.inspector,
            scope: self.workspace.scope,
            expanded: self.workspace.expanded.clone(),
            file: self.workspace.file,
            hunk: self.workspace.hunk,
            change_scroll: self.workspace.scroll,
            transcript_scroll: self.scroll.offset(),
        };
        let view = SavedView {
            snapshot: snapshot.clone(),
            check: self
                .checks
                .last()
                .map(|check| (check.command.clone(), check.exit.word())),
            revision: self.changes.as_ref().map(ChangeSet::revision),
            tree,
        };
        let mut failure = None;
        if let (Some(store), Some(session)) = (&self.sessions, self.session.as_ref()) {
            if let Err(error) = store.save_view(session, &view.to_json().to_string()) {
                failure = Some(error.to_string());
            }
        }
        if let Some(error) = failure
            && !self.view_warned
        {
            self.view_warned = true;
            self.transcript.push_notice(format!(
                "warning: the view will not be restored after a restart: {error}"
            ));
        }
        if self.workspace_memory.len() >= WORKSPACE_MEMORY
            && !self.workspace_memory.contains_key(&id)
        {
            if let Some(oldest) = self.workspace_memory.keys().next().cloned() {
                self.workspace_memory.remove(&oldest);
            }
        }
        self.workspace_memory.insert(id, snapshot);
    }

    /// Put a returning session's selection and pin back.
    ///
    /// An in-process switch uses the copy made on the way out. A restart has no
    /// such copy, so it reads the view saved beside the session; a session
    /// without one opens exactly as it does today.
    ///
    /// The change view is re-collected rather than reused: the pinned anchor
    /// is matched against fresh bytes, so a hunk that moved reports `moved`
    /// and one that changed reports `stale` instead of pointing elsewhere.
    fn restore_workspace(&mut self, id: &str) {
        let snapshot = self.workspace_memory.get(id).cloned().or_else(|| {
            let store = self.sessions.as_ref()?;
            let payload = store.load_view(&SessionId::from_text(id)).ok().flatten()?;
            let value: serde_json::Value = serde_json::from_str(&payload).ok()?;
            SavedView::parse(&value).map(|view| view.snapshot)
        });
        let Some(snapshot) = snapshot else {
            return;
        };
        self.workspace_memory
            .insert(id.to_owned(), snapshot.clone());
        self.workspace.open = snapshot.open;
        self.workspace.anchor = snapshot.anchor;
        self.workspace.selected = snapshot.selected;
        self.workspace.pinned = snapshot.pinned;
        self.workspace.inspector = snapshot.inspector;
        self.workspace.scope = snapshot.scope;
        self.workspace.expanded = snapshot.expanded;
        self.workspace.file = snapshot.file;
        self.workspace.hunk = snapshot.hunk;
        self.workspace.scroll = snapshot.change_scroll;
        self.workspace.clamp(self.transcript.rows().len());
        self.scroll.restore(snapshot.transcript_scroll);
        if self.workspace.inspector == Inspector::Changes {
            self.inspect(snapshot.scope);
        }
    }

    /// Say what the stored session last did and what this restart restored.
    ///
    /// Every line is a stored fact: the last journaled turn, the newest check
    /// that was recorded before the restart, and whether the tree moved while
    /// Niki was closed. Nothing here claims a check is still fresh; the check
    /// line says to re-run it, and the ordinary `stale` badge takes over once
    /// the checks pane has a new result.
    fn resume_notice(&mut self, id: &str) {
        let session = SessionId::from_text(id);
        let Some(store) = self.sessions.as_ref() else {
            return;
        };
        let events = store.events(&session).unwrap_or_default();
        let view = store
            .load_view(&session)
            .ok()
            .flatten()
            .and_then(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
            .and_then(|value| SavedView::parse(&value));
        let last_turn = events.iter().map(|event| event.turn).max();
        let stop = events
            .iter()
            .rev()
            .find(|event| event.kind == "turn_end")
            .and_then(|event| serde_json::from_str::<serde_json::Value>(&event.payload).ok())
            .and_then(|payload| payload.get("reason")?.as_str().map(str::to_owned));
        let stamp = tree_stamp(&self.status.cwd);
        let current_revision = self.changes.as_ref().map(ChangeSet::revision);
        let mut notices = Vec::new();
        if let Some(turn) = last_turn {
            let stopped = match stop.as_deref() {
                Some("end_turn") => " · finished".to_owned(),
                Some("cancelled") => " · cancelled".to_owned(),
                Some("error") => " · failed".to_owned(),
                Some(other) => format!(" · {other}"),
                None => String::new(),
            };
            notices.push(format!("left after turn {turn}{stopped}"));
        }
        if let Some(view) = &view {
            if let Some((command, word)) = &view.check {
                let stale = view
                    .revision
                    .as_ref()
                    .zip(current_revision.as_ref())
                    .is_some_and(|(saved, now)| saved != now);
                let state = if stale {
                    "stale: the tree changed since that check"
                } else {
                    "recorded before this restart; re-run to confirm"
                };
                notices.push(format!("last check: {command} · {word} · {state}"));
            }
            if let (Some(saved), Some(now)) = (view.tree.as_ref(), stamp.as_ref()) {
                notices.push(if saved == now {
                    "the tree is unchanged since you left".to_owned()
                } else {
                    "the tree changed since you left".to_owned()
                });
            }
        }
        if let Some(anchor) = &self.workspace.anchor {
            notices.push(format!(
                "pinned {} is open from last time",
                anchor.range_label()
            ));
        }
        for notice in notices {
            self.transcript.push_notice(notice);
        }
    }

    /// Enter on the rail: open the selected session, or say why it cannot.
    fn activate_rail(&mut self) -> Option<Command> {
        let entry = self
            .workspace
            .rail
            .get(self.workspace.rail_selected)
            .cloned()?;
        if self.session_id() == Some(entry.id.as_str()) {
            self.transcript
                .push_notice("this is the session you are in");
            return None;
        }
        if !same_root(&entry.cwd, &self.status.cwd) {
            self.transcript.push_notice(format!(
                "{} is rooted at {}; run `niki --root {}` to open it",
                entry.title, entry.cwd, entry.cwd
            ));
            return None;
        }
        self.resume(Some(&entry.id))
    }

    /// Ctrl+X on the rail: fold the attention marker without answering it.
    fn dismiss_attention(&mut self) {
        let Some(entry) = self
            .workspace
            .rail
            .get(self.workspace.rail_selected)
            .cloned()
        else {
            return;
        };
        let Some(key) = entry.state.attention_key() else {
            self.transcript
                .push_notice("this session has no attention marker");
            return;
        };
        let marker = format!("{}:{}", entry.id, key);
        if !self.dismissed_attention.insert(marker) {
            return;
        }
        if let Some(row) = self
            .workspace
            .rail
            .iter_mut()
            .find(|row| row.id == entry.id)
        {
            row.state = RailState::Hidden;
        }
        self.transcript.push_notice(format!(
            "hid the attention marker for {}; the request is still pending",
            entry.title
        ));
    }

    /// Move the conversation or rail cursor, keeping the composer untouched.
    pub fn workspace_move(&mut self, delta: isize) {
        if !self.workspace.open {
            return;
        }
        match self.workspace.focus {
            Pane::Rail => {
                self.workspace.move_rail(delta);
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Changes => {
                if let Some(changes) = self.changes.as_ref() {
                    if changes.scope == Scope::AllFiles {
                        self.workspace.move_all(delta, changes);
                    } else {
                        self.workspace.move_change(delta, changes);
                    }
                }
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Checks => {
                self.workspace.move_check(delta, self.checks.len());
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Processes => {
                let listed = self.process_list().len();
                self.workspace.move_process(delta, listed);
            }
            Pane::Conversation | Pane::Inspector => {
                let rows = self.transcript.rows().len();
                self.workspace.move_selection(delta, rows);
            }
        }
    }

    /// Show the change view, opening the workspace and collecting its scope.
    ///
    /// The collection runs on its own thread, so this answers while a turn is
    /// running; the inspector repaints when the answer arrives.
    pub fn inspect_changes(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_changes(self.workspace.scope);
        self.inspect(self.workspace.scope);
    }

    /// Switch the change view to the next scope.
    pub fn cycle_scope(&mut self) {
        if !self.workspace.open || self.workspace.inspector != Inspector::Changes {
            return;
        }
        self.workspace.scope = self.workspace.scope.next();
        self.workspace.show_changes(self.workspace.scope);
        self.inspect(self.workspace.scope);
    }

    /// Open the inspector on the selected row, or refresh the change view.
    ///
    /// In the all-files scope the refresh is also the expansion request: the
    /// selected path is the one whose hunks the next collection reads.
    pub fn inspect_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            if self.workspace.scope == Scope::AllFiles {
                if let Some(changes) = self.changes.as_ref() {
                    if let Some(entry) = changes.entries.get(self.workspace.file) {
                        self.workspace.expanded = Some(entry.path.clone());
                    }
                }
            }
            self.inspect(self.workspace.scope);
            return;
        }
        if self.workspace.inspector == Inspector::Checks {
            self.transcript
                .push_notice("checks need no inspect step; f9 attaches the selected one");
            return;
        }
        if self.workspace.inspector == Inspector::Processes {
            self.transcript
                .push_notice("ctrl+x stops the selected process; f9 does not attach it");
            return;
        }
        if self.workspace.selected.is_none() {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        }
        self.workspace.inspector_open = true;
        self.workspace.focus = Pane::Inspector;
    }

    /// Pin the selected row or hunk so new output cannot pull it away.
    pub fn pin_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if matches!(
            self.workspace.inspector,
            Inspector::Checks | Inspector::Processes
        ) {
            self.transcript
                .push_notice("checks and processes are already pinned evidence");
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            if self.all_files_unexpanded() {
                self.transcript
                    .push_notice("f7 expands the selected file first");
                return;
            }
            let Some(changes) = self.changes.as_ref() else {
                self.transcript
                    .push_notice("no change view yet; f4 collects one");
                return;
            };
            match self.workspace.pin_hunk(changes) {
                Some(anchor) => self
                    .transcript
                    .push_notice(format!("pinned {}", anchor.range_label())),
                None => self
                    .transcript
                    .push_notice("select a hunk with up or down first"),
            }
            return;
        }
        let Some(index) = self.workspace.selected else {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        };
        self.workspace.pinned = Some(index);
        self.workspace.inspector_open = true;
        self.workspace.focus = Pane::Inspector;
    }

    /// Put the inspected row's or hunk's reference in the draft, at the caret.
    ///
    /// A reference is visible and editable, so a correction typed after it
    /// reaches the model with the evidence it names. A pinned hunk wins over
    /// the cursor: the comment stays on the lines the person pinned, and a
    /// stale pin is refused rather than moved to a different hunk.
    pub fn attach_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            self.attach_change();
            return;
        }
        if self.workspace.inspector == Inspector::Checks {
            self.attach_check();
            return;
        }
        if self.workspace.inspector == Inspector::Processes {
            self.transcript
                .push_notice("the processes pane has no attachment; ctrl+x stops the selection");
            return;
        }
        let Some(index) = self.workspace.inspected() else {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        };
        let Some(row) = self.transcript.rows().get(index) else {
            return;
        };
        let reference = attachment_reference(index, row);
        self.attach_text(reference);
    }

    /// Insert one attached reference and remember it for the receipt.
    fn attach_text(&mut self, text: String) {
        let label = text.lines().next().unwrap_or_default().to_owned();
        let lines = text.lines().count();
        let chars = text.chars().count();
        self.composer.insert_str(&text);
        self.history.reset();
        self.refresh_completion();
        self.evidence.push(Evidence {
            text,
            label,
            lines,
            chars,
            revision: self.edit_serial,
        });
    }

    /// Attach the pinned hunk, or the selected one when nothing is pinned.
    fn attach_change(&mut self) {
        if self.all_files_unexpanded() {
            self.transcript
                .push_notice("f7 expands the selected file first");
            return;
        }
        let Some(changes) = self.changes.as_ref() else {
            self.transcript
                .push_notice("no change view yet; f4 collects one");
            return;
        };
        let reference = match self.workspace.anchor_state(changes) {
            AnchorState::Fresh(anchor) => {
                let Some((entry, change)) = changes.hunk_at(&anchor) else {
                    self.transcript.push_notice(format!(
                        "the pinned hunk at {} is gone; f8 re-pins the selection",
                        anchor.range_label()
                    ));
                    return;
                };
                change::attachment_text(entry, change)
            }
            AnchorState::Moved(current) => {
                let pinned = self.workspace.anchor.as_ref().expect("moved has an anchor");
                let Some((entry, change)) = changes.hunk_at(&current) else {
                    self.transcript.push_notice(format!(
                        "the pinned hunk at {} is gone; f8 re-pins the selection",
                        pinned.range_label()
                    ));
                    return;
                };
                // The comment keeps its own words but names both ranges, so a
                // moved hunk is offered rather than silently retargeted.
                format!(
                    "[moved from {} to {}]\n{}",
                    pinned.range_label(),
                    current.range_label(),
                    change::attachment_text(entry, change)
                )
            }
            AnchorState::Stale => {
                let anchor = self.workspace.anchor.as_ref().expect("stale has an anchor");
                self.transcript.push_notice(format!(
                    "the pinned hunk at {} changed; f8 re-pins the selection",
                    anchor.range_label()
                ));
                return;
            }
            AnchorState::Gone => {
                let anchor = self.workspace.anchor.as_ref().expect("gone has an anchor");
                self.transcript.push_notice(format!(
                    "{} is no longer in this view; f3 switches to the working tree",
                    anchor.path
                ));
                return;
            }
            AnchorState::None => {
                let Some((entry, change)) = self.workspace.selected_change(changes) else {
                    self.transcript
                        .push_notice("select a hunk with up or down first");
                    return;
                };
                change::attachment_text(entry, change)
            }
        };
        self.attach_text(reference);
    }

    /// Open the receipt for the draft as it stands.
    ///
    /// Only items whose exact text is still in the draft are listed, so an
    /// edited or deleted reference simply stops appearing. The facts name the
    /// limits too: token counts are a rough local estimate and provider-managed
    /// context is not visible here.
    pub fn open_receipt(&mut self) {
        let text = self.composer.text().to_owned();
        let mut items = Vec::new();
        let mut references = 0;
        for evidence in &self.evidence {
            if !text.contains(&evidence.text) {
                continue;
            }
            references += 1;
            items.push(ReceiptItem {
                label: evidence.label.clone(),
                detail: format!(
                    "{} · {} · edit {}",
                    plural(evidence.lines, "line"),
                    plural(evidence.chars, "char"),
                    evidence.revision
                ),
                preview: evidence.text.lines().take(40).map(str::to_owned).collect(),
                target: ReceiptTarget::Text(evidence.text.clone()),
            });
        }
        let mut images = 0;
        for attached in &self.images {
            let chip = image_chip(attached.number, &attached.image.name);
            if !text.contains(&chip) {
                continue;
            }
            images += 1;
            let image = &attached.image;
            items.push(ReceiptItem {
                label: chip.clone(),
                detail: format!(
                    "{}×{} {} · {}",
                    image.width,
                    image.height,
                    image.media_type.extension(),
                    human_bytes(image.byte_size())
                ),
                preview: Vec::new(),
                target: ReceiptTarget::Image(chip),
            });
        }
        let chars = text.chars().count();
        let lines = text.lines().count();
        let mut facts = vec![
            format!(
                "next request: {} · {} · about {} tokens (rough local estimate)",
                plural(lines, "line"),
                plural(chars, "char"),
                chars / 4
            ),
            format!(
                "attached: {} · {} (image bytes are sent beside the text)",
                plural(references, "reference"),
                plural(images, "image")
            ),
        ];
        let pinned = match self.workspace.anchor.as_ref() {
            Some(anchor) => {
                let state = self.changes.as_ref().map_or("not collected", |changes| {
                    self.workspace.anchor_state(changes).word()
                });
                format!("pinned: {} · {state}", anchor.range_label())
            }
            None => "pinned: nothing".to_owned(),
        };
        facts.push(pinned);
        facts.push(format!("model: {}", self.status.model));
        facts.push(
            "not shown: provider-managed context, tool schemas and the system prompt".to_owned(),
        );
        self.modal = Some(Modal::Receipt(ReceiptModal::new(items, facts)));
    }

    /// Whether the all-files list is showing with nothing expanded, so there is
    /// no hunk to pin or attach yet.
    fn all_files_unexpanded(&self) -> bool {
        self.changes.as_ref().is_some_and(|changes| {
            changes.scope == Scope::AllFiles
                && changes
                    .entries
                    .get(self.workspace.file)
                    .is_none_or(|entry| entry.hunks.is_empty())
        })
    }

    /// Scroll the change view by `delta` lines.
    fn scroll_inspector(&mut self, delta: isize) {
        let total = self
            .changes
            .as_ref()
            .map_or(0, |changes| change::view_lines(changes).len());
        self.workspace.scroll_changes(delta, total);
    }

    /// Let the inspector own the body, or give it back.
    pub fn maximize_inspector(&mut self) {
        if !self.workspace.open {
            return;
        }
        self.workspace.maximized = !self.workspace.maximized;
        if self.workspace.maximized {
            self.workspace.inspector_open = true;
            self.workspace.focus = Pane::Inspector;
        }
    }

    /// Show the checks pane, opening the workspace when it is closed.
    pub fn open_checks(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_checks();
        self.workspace.move_check(0, self.checks.len());
    }

    /// Show the background-processes pane, opening the workspace when closed.
    pub fn open_processes(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_processes();
        self.workspace.move_process(0, self.process_list().len());
    }

    /// The shell checks this session recorded, oldest first.
    #[must_use]
    pub fn checks(&self) -> &[CheckRecord] {
        &self.checks
    }

    /// The current edit serial; a check with a lower serial is stale.
    #[must_use]
    pub fn edit_serial(&self) -> u64 {
        self.edit_serial
    }

    /// The background processes the host shared, refreshed from the registry.
    #[must_use]
    pub fn process_list(&self) -> Vec<ProcessInfo> {
        self.processes
            .as_ref()
            .map(|processes| processes.list())
            .unwrap_or_default()
    }

    /// Stop the process selected in the processes pane, and no other.
    pub fn stop_selected_process(&mut self) {
        if !self.workspace.open || self.workspace.inspector != Inspector::Processes {
            self.transcript
                .push_notice("open the processes pane with f12 first");
            return;
        }
        let listed = self.process_list();
        let Some(info) = listed.get(self.workspace.process_selected) else {
            self.transcript
                .push_notice("no background process is selected");
            return;
        };
        let Some(processes) = self.processes.clone() else {
            self.transcript.push_notice("no background processes");
            return;
        };
        match processes.stop(info.id) {
            StopOutcome::Signalled => self
                .transcript
                .push_notice(format!("stop requested for process {}", info.id)),
            StopOutcome::AlreadyFinished => self
                .transcript
                .push_notice(format!("process {} had already finished", info.id)),
            StopOutcome::Unknown => self
                .transcript
                .push_notice(format!("no background process {}", info.id)),
        }
    }

    /// Put the selected check's command and bounded output in the draft.
    fn attach_check(&mut self) {
        let Some(check) = self.checks.get(self.workspace.check_selected) else {
            self.transcript
                .push_notice("no check is selected; f11 lists them");
            return;
        };
        let reference = check.attachment_text(self.edit_serial);
        self.attach_text(reference);
    }

    /// Scroll the checks detail by `delta` lines.
    fn scroll_checks(&mut self, delta: isize) {
        let total = self
            .checks
            .get(self.workspace.check_selected)
            .map_or(0, checks::detail_height);
        self.workspace.scroll_check(delta, total);
    }

    /// Scroll the process detail by `delta` lines.
    fn scroll_processes(&mut self, delta: isize) {
        let total = self
            .process_list()
            .get(self.workspace.process_selected)
            .map_or(0, |info| checks::process_detail(info).len());
        self.workspace.scroll_process(delta, total);
    }

    /// Open the command palette over the commands and workspace actions.
    ///
    /// The chords come from the live keymap, so a `[keys]` override is what the
    /// palette shows and what the footer hints. A row whose action cannot run
    /// yet stays listed with its reason; Enter on it does nothing rather than
    /// silently failing.
    pub fn open_palette(&mut self) {
        let mut entries: Vec<PaletteEntry> = Vec::new();
        for info in niki_commands::COMMANDS {
            entries.push(PaletteEntry {
                kind: PaletteKind::Command,
                key: info.name.to_owned(),
                label: info.name.to_owned(),
                detail: info.summary.to_owned(),
                chord: None,
                disabled: None,
            });
        }
        let actions = [
            Action::Workspace,
            Action::FocusNext,
            Action::Inspect,
            Action::Pin,
            Action::AttachEvidence,
            Action::Changes,
            Action::Scope,
            Action::Maximize,
            Action::Checks,
            Action::Processes,
            Action::StopProcess,
            Action::Back,
            Action::Help,
            Action::SessionBrowser,
            Action::Transcript,
            Action::ToggleToolOutput,
            Action::CopyAnswer,
            Action::OpenEditor,
            Action::ToggleAutoApprove,
        ];
        for action in actions {
            entries.push(PaletteEntry {
                kind: PaletteKind::Action,
                key: action.as_str().to_owned(),
                label: action.as_str().to_owned(),
                detail: describe(action).to_owned(),
                chord: self.keymap.binding_for(action).map(chord_label),
                disabled: self.palette_disabled(action),
            });
        }
        self.modal = Some(Modal::Palette(PaletteModal::new(entries)));
    }

    /// Open the actions that apply to the evidence under the inspector.
    ///
    /// This is the palette again, over a context-sized list: the same ranking,
    /// the same live chords and the same disabled reasons. It exists so Enter
    /// on a row, a hunk or a check does something useful, and so that action
    /// stays one keystroke away when the chord is forgotten. Opening or closing
    /// the sheet never touches the draft or the selection; only choosing the
    /// attach action writes to the composer.
    pub fn open_context_actions(&mut self) {
        let actions: &[Action] = match self.workspace.inspector {
            Inspector::Row => &[
                Action::AttachEvidence,
                Action::Pin,
                Action::Maximize,
                Action::Changes,
                Action::Checks,
                Action::Processes,
                Action::Back,
            ],
            Inspector::Changes => &[
                Action::AttachEvidence,
                Action::Pin,
                Action::Scope,
                Action::Maximize,
                Action::Checks,
            ],
            Inspector::Checks => &[Action::AttachEvidence, Action::Processes, Action::Back],
            Inspector::Processes => &[Action::StopProcess, Action::Checks, Action::Back],
        };
        let entries = actions
            .iter()
            .copied()
            .map(|action| PaletteEntry {
                kind: PaletteKind::Action,
                key: action.as_str().to_owned(),
                label: context_label(self.workspace.inspector, action).to_owned(),
                detail: describe(action).to_owned(),
                chord: self.keymap.binding_for(action).map(chord_label),
                disabled: self.palette_disabled(action),
            })
            .collect();
        self.modal = Some(Modal::Palette(PaletteModal::new(entries)));
    }

    /// Why a workspace action cannot run yet, when it cannot.
    fn palette_disabled(&self, action: Action) -> Option<String> {
        let needs_workspace = matches!(
            action,
            Action::FocusNext
                | Action::Inspect
                | Action::Pin
                | Action::AttachEvidence
                | Action::Scope
                | Action::Maximize
                | Action::Back
        );
        if needs_workspace && !self.workspace.open {
            return Some("workspace is closed".to_owned());
        }
        if action == Action::Scope && self.workspace.inspector != Inspector::Changes {
            return Some("open the change view with f4 first".to_owned());
        }
        if action == Action::StopProcess
            && (!self.workspace.open || self.workspace.inspector != Inspector::Processes)
        {
            return Some("open the processes pane with f12 first".to_owned());
        }
        if self.workspace.inspector == Inspector::Changes {
            if matches!(action, Action::Pin | Action::AttachEvidence) && self.changes.is_none() {
                return Some("no change view collected".to_owned());
            }
            return None;
        }
        if self.workspace.inspector == Inspector::Checks
            && action == Action::AttachEvidence
            && self.checks.is_empty()
        {
            return Some("no checks recorded yet".to_owned());
        }
        let needs_row = matches!(action, Action::Inspect | Action::Pin);
        if needs_row && self.workspace.selected.is_none() {
            return Some("no row selected".to_owned());
        }
        if action == Action::AttachEvidence && self.workspace.inspected().is_none() {
            return Some("no row selected".to_owned());
        }
        None
    }

    /// Open the `[ui]` settings on their current values.
    pub fn open_settings(&mut self) {
        self.config_baseline = match &self.config_path {
            None => ConfigBaseline::Unknown,
            Some(path) => match std::fs::read(path) {
                Ok(bytes) => ConfigBaseline::Read(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    ConfigBaseline::Missing
                }
                Err(error) => {
                    self.transcript.push_error(format!(
                        "could not read {}: {error}; settings will not be saved",
                        path.display()
                    ));
                    ConfigBaseline::Unknown
                }
            },
        };
        let state = SettingsState {
            theme: self.palette.name.to_owned(),
            motion: match self.motion {
                Motion::Full => "full",
                Motion::Reduced => "reduced",
            }
            .to_owned(),
            glyphs: if self.glyphs.is_ascii() {
                "ascii"
            } else {
                "unicode"
            }
            .to_owned(),
            welcome: self.effects.welcome,
            progress: self.effects.progress,
            shimmer: self.effects.shimmer,
            title: self.effects.title,
        };
        let themes = PALETTES
            .iter()
            .map(|palette| palette.name.to_owned())
            .collect();
        let sources = self.settings_sources();
        let keys = self
            .keymap
            .bindings()
            .iter()
            .filter_map(|binding| {
                let action = binding.action.as_str();
                (!action.is_empty()).then(|| (action.to_owned(), chord_label(binding)))
            })
            .collect();
        self.modal = Some(Modal::Settings(
            SettingsModal::new(state, themes)
                .with_sources(sources)
                .with_keys(keys, self.key_conflict()),
        ));
    }

    /// Why the file's `[keys]` no longer validates, if it changed under us.
    ///
    /// Startup refuses a bad table, so this can only report an edit made while
    /// the app is running. A file that does not parse is named as such rather
    /// than treated as "no overrides".
    fn key_conflict(&self) -> Option<String> {
        let path = self.config_path.as_ref()?;
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(_) => return None,
        };
        let config = match Config::from_str(&text) {
            Ok(config) => config,
            Err(_) => return Some("config.toml does not parse; keys were not checked".to_owned()),
        };
        niki_tui::Keymap::with_overrides(&config.keys)
            .err()
            .map(|error| error.to_string())
    }

    /// Where each `[ui]` value's effective value came from, in row order.
    ///
    /// `NIKI_ASCII` and `NIKI_REDUCED_MOTION` outrank the file at startup, so
    /// the screen says "environment" for those two. Every other row is
    /// "config" when the baseline holds the key and the default otherwise.
    fn settings_sources(&self) -> [Option<&'static str>; 7] {
        let ascii = match std::env::var("NIKI_ASCII") {
            Ok(value) => matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "ascii"
            ),
            Err(_) => false,
        };
        let reduced_motion = match std::env::var("NIKI_REDUCED_MOTION") {
            Ok(value) => matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on" | "reduce" | "reduced"
            ),
            Err(_) => false,
        };
        let in_file = |key: &str| match &self.config_baseline {
            ConfigBaseline::Read(bytes) => config_has_ui_key(bytes, key),
            _ => false,
        };
        let source = |key: &str, environment: bool| -> Option<&'static str> {
            if environment {
                Some("environment")
            } else if in_file(key) {
                Some("config")
            } else {
                None
            }
        };
        [
            source("theme", false),
            source("motion", reduced_motion),
            source("glyphs", ascii),
            source("welcome", false),
            source("progress", false),
            source("shimmer", false),
            source("title", false),
        ]
    }

    /// Apply a settings preview to the running screen without writing it.
    fn sync_settings(&mut self, state: SettingsState) {
        self.palette = palette(&state.theme).unwrap_or(&NIKI);
        self.motion = Motion::from_value(Some(&state.motion));
        self.glyphs = GlyphMode::from_value(Some(&state.glyphs));
        self.effects.welcome = state.welcome;
        self.effects.progress = state.progress;
        self.effects.shimmer = state.shimmer;
        self.effects.title = state.title;
    }

    /// Commit the staged settings: apply them live, then write each key.
    ///
    /// A key that was saved stops being staged; a conflict or a write error
    /// stops the walk and leaves the remaining rows staged, so `Ctrl+S` can be
    /// retried after the file is reloaded.
    fn commit_settings(&mut self, settings: &[Setting]) {
        let state = match self.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.state().clone(),
            _ => return,
        };
        self.sync_settings(state);
        let path = self
            .config_path
            .as_ref()
            .map(|path| path.display().to_string());
        let mut session_only = false;
        for setting in settings {
            match self.write_ui(setting) {
                UiWrite::Written => {
                    if let Some(Modal::Settings(modal)) = self.modal.as_mut() {
                        modal.mark_saved(setting);
                    }
                }
                UiWrite::SessionOnly => {
                    session_only = true;
                    if let Some(Modal::Settings(modal)) = self.modal.as_mut() {
                        modal.mark_saved(setting);
                    }
                }
                UiWrite::Conflict => {
                    let text = match &path {
                        Some(path) => format!(
                            "not saved: {path} changed on disk; r reloads, o overwrites, esc keeps the file"
                        ),
                        None => "not saved: no configuration file".to_owned(),
                    };
                    self.set_settings_status(text, true);
                    if let Some(Modal::Settings(modal)) = self.modal.as_mut() {
                        modal.set_conflict();
                    }
                    if let Some(path) = &self.config_path {
                        self.transcript.push_notice(format!(
                            "{} changed on disk; the remaining settings were not saved",
                            path.display()
                        ));
                    }
                    return;
                }
                UiWrite::Error(error) => {
                    self.set_settings_status(format!("not saved: {error}"), true);
                    self.transcript.push_error(error);
                    return;
                }
            }
        }
        let text = match (path, session_only) {
            (None, _) => "no configuration file; this session only".to_owned(),
            (Some(_), true) => "kept for this session; the file was not saved".to_owned(),
            (Some(path), false) => format!("saved to {path}"),
        };
        self.set_settings_status(text, false);
    }

    /// Put a save result beside the settings rows; a closed modal ignores it.
    fn set_settings_status(&mut self, text: String, error: bool) {
        if let Some(Modal::Settings(modal)) = self.modal.as_mut() {
            modal.set_status(text, error);
        }
    }

    /// `r` after a refused save: take the file that is on disk now as the
    /// baseline, keep the staged values, and let `Ctrl+S` retry against it.
    fn reload_config_after_conflict(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        match std::fs::read(&path) {
            Ok(bytes) => {
                self.config_baseline = ConfigBaseline::Read(bytes);
                self.set_settings_status(
                    format!("reloaded {}; ctrl+s retries", path.display()),
                    false,
                );
            }
            Err(error) => self.set_settings_status(
                format!("could not reload {}: {error}", path.display()),
                true,
            ),
        }
    }

    /// `o` after a refused save: the person chose this write over the edit on
    /// disk, so re-read the file as the baseline and write only the staged keys.
    /// Unrelated tables and comments still survive `update_ui`.
    fn overwrite_settings_after_conflict(&mut self) {
        let Some(path) = self.config_path.clone() else {
            return;
        };
        let staged = match self.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.changed(),
            _ => return,
        };
        if staged.is_empty() {
            self.set_settings_status("nothing is staged".to_owned(), false);
            return;
        }
        match std::fs::read(&path) {
            Ok(bytes) => self.config_baseline = ConfigBaseline::Read(bytes),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                self.config_baseline = ConfigBaseline::Missing;
            }
            Err(error) => {
                self.set_settings_status(
                    format!("could not read {}: {error}", path.display()),
                    true,
                );
                return;
            }
        }
        self.commit_settings(&staged);
    }

    /// Persist one `[ui]` key, when the host named a configuration file.
    ///
    /// A screen without a file keeps the change for the session and says
    /// nothing: there is nowhere to write. A file that changed since the
    /// settings screen opened is not overwritten: the change stays on screen
    /// for this session and a notice asks the person to reopen the screen,
    /// which reloads the file.
    fn write_ui(&mut self, setting: &Setting) -> UiWrite {
        let Some(path) = &self.config_path else {
            return UiWrite::SessionOnly;
        };
        let expected = match &self.config_baseline {
            ConfigBaseline::Read(bytes) => Some(bytes.as_slice()),
            ConfigBaseline::Missing => None,
            ConfigBaseline::Unknown => return UiWrite::SessionOnly,
        };
        match niki_config::write::update_ui(path, expected, setting.key(), &setting.toml()) {
            Ok(niki_config::write::Update::Written) => {
                self.config_baseline = match std::fs::read(path) {
                    Ok(bytes) => ConfigBaseline::Read(bytes),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                        ConfigBaseline::Missing
                    }
                    Err(_) => ConfigBaseline::Unknown,
                };
                UiWrite::Written
            }
            Ok(niki_config::write::Update::Conflict) => UiWrite::Conflict,
            Err(error) => UiWrite::Error(error.to_string()),
        }
    }

    fn modal_key(&mut self, key: KeyEvent) -> Option<Command> {
        let outcome = self.modal.as_mut()?.handle_key(key);
        match outcome {
            Outcome::Stay => None,
            Outcome::Close => {
                // A settings screen restores its staged values on the way out,
                // so the live screen follows the modal back before it drops it.
                if let Some(Modal::Settings(modal)) = self.modal.as_ref() {
                    let state = modal.state().clone();
                    self.sync_settings(state);
                }
                self.modal = None;
                self.pending = None;
                self.question = None;
                self.local_shell = None;
                None
            }
            Outcome::Answer(answer) => {
                self.modal = None;
                self.pending = None;
                self.question = None;
                if let Some(command) = self.local_shell.take() {
                    return self.local_answer(command, answer);
                }
                self.status.turn = TurnState::Working;
                Some(Command::Answer(answer))
            }
            Outcome::Question(reply) => {
                self.modal = None;
                self.question = None;
                self.status.turn = TurnState::Working;
                Some(Command::AnswerQuestion(reply))
            }
            Outcome::Model(spec) => {
                self.modal = None;
                Some(Command::SelectModel(spec))
            }
            Outcome::Connected(request) => {
                self.modal = None;
                self.apply_connect(request)
            }
            Outcome::Sync => {
                let state = match self.modal.as_ref() {
                    Some(Modal::Settings(modal)) => modal.state().clone(),
                    _ => return None,
                };
                self.sync_settings(state);
                None
            }
            Outcome::Apply(settings) => {
                self.commit_settings(&settings);
                None
            }
            Outcome::ReloadConfig => {
                self.reload_config_after_conflict();
                None
            }
            Outcome::OverwriteConfig => {
                self.overwrite_settings_after_conflict();
                None
            }
            Outcome::Session(id) => {
                self.modal = None;
                self.resume(Some(&id))
            }
            Outcome::Draft(id) => {
                self.recall_draft(id);
                None
            }
            Outcome::DeleteDraft(id) => {
                self.delete_draft(id);
                None
            }
            Outcome::Rename(id, name) => {
                self.rename_draft(id, &name);
                None
            }
            Outcome::Trust => {
                self.modal = None;
                self.grant_trust()
            }
            Outcome::Palette(choice) => {
                self.modal = None;
                match choice.kind {
                    PaletteKind::Command => self.slash(&choice.key),
                    PaletteKind::Action => {
                        Action::from_str(&choice.key).and_then(|action| self.perform_action(action))
                    }
                }
            }
            Outcome::ReceiptRemove(target) => {
                match target {
                    ReceiptTarget::Text(text) => {
                        let label = text.lines().next().unwrap_or_default().to_owned();
                        if self.composer.remove(&text) {
                            self.evidence.retain(|evidence| evidence.text != text);
                            self.transcript
                                .push_notice(format!("removed {label} from the draft"));
                        } else {
                            self.transcript.push_notice(
                                "the reference changed or is gone; edit it in the composer",
                            );
                        }
                    }
                    ReceiptTarget::Image(chip) => {
                        if self.composer.remove(&chip) {
                            self.images.retain(|attached| {
                                image_chip(attached.number, &attached.image.name) != chip
                            });
                            self.transcript
                                .push_notice(format!("removed {chip} from the draft"));
                        } else {
                            self.transcript
                                .push_notice("the image chip is no longer in the draft");
                        }
                    }
                }
                self.open_receipt();
                None
            }
        }
    }

    /// Record the grant the question asked for, then recompose the system
    /// prompt so the project's instruction files reach the next turn.
    ///
    /// Project hooks are loaded once at startup, so they wait for the next
    /// launch; the notice says so rather than implying otherwise.
    fn grant_trust(&mut self) -> Option<Command> {
        let grant = self.trust_grant.as_ref()?;
        match grant() {
            Ok(()) => {
                let root = self.status.cwd.clone();
                self.transcript.push_notice(format!(
                    "trusted {root} · project skills and instruction files load from the next turn; project hooks load on the next launch"
                ));
                self.refresh_system
                    .as_ref()
                    .map(|refresh| Command::RefreshSystem(refresh()))
            }
            Err(error) => {
                self.transcript
                    .push_error(format!("could not record trust: {error}"));
                None
            }
        }
    }

    /// Drop the overlay and any answer it was waiting for, and the queue with
    /// it: a stopped turn is not going to be followed by what waited on it.
    fn cancel(&mut self) {
        self.modal = None;
        self.pending = None;
        self.question = None;
        self.local_shell = None;
        self.queued.clear();
        if self.status.turn == TurnState::Waiting {
            self.status.turn = TurnState::Working;
        }
    }

    /// Fold one event from the running turn into the screen.
    pub fn apply(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::Text(delta) => {
                self.transcript.push_assistant(&delta);
                if self.status.turn == TurnState::Idle {
                    self.status.turn = TurnState::Working;
                }
            }
            AgentEvent::ToolStart { name, arguments } => {
                self.journal_calls += 1;
                let call_id = format!("{}.{}", self.journal_turn, self.journal_calls);
                self.journal_pending.push(call_id.clone());
                let payload = serde_json::json!({
                    "arguments": niki_session::bounded_text(&arguments),
                });
                self.journal_event("tool_start", Some(&call_id), Some(&name), payload);
                self.pending_file = written_path(&name, &arguments);
                if name == "shell" {
                    self.pending_check = Some(checks::shell_command(
                        &arguments,
                        Path::new(&self.status.cwd),
                    ));
                }
                self.transcript.push_tool_call(&name, &arguments);
            }
            AgentEvent::ToolEnd {
                name,
                output,
                is_error,
                execution,
            } => {
                if is_error {
                    self.pending_file = None;
                } else if let Some(path) = self.pending_file.take() {
                    self.turn_files.insert(path);
                }
                // A `!` line runs straight through the host and reports only an
                // end; there is no journaled start to pair it with.
                let call_id = self.journal_pending.pop();
                if let Some(call_id) = &call_id {
                    let execution = execution.as_ref().map(|outcome| {
                        serde_json::json!({
                            "exit_code": outcome.exit_code,
                            "duration_ms": outcome.duration_ms,
                            "stdout_bytes": outcome.stdout_bytes,
                            "stderr_bytes": outcome.stderr_bytes,
                            "stdout_truncated": outcome.stdout_truncated,
                            "stderr_truncated": outcome.stderr_truncated,
                        })
                    });
                    let payload = serde_json::json!({
                        "output": niki_session::bounded_text(&output),
                        "is_error": is_error,
                        "execution": execution,
                    });
                    self.journal_event("tool_end", Some(call_id), Some(&name), payload);
                }
                self.record_check(
                    &name,
                    &output,
                    is_error,
                    execution.as_ref(),
                    call_id.as_deref(),
                );
                self.transcript.push_tool_result(&name, &output, is_error);
            }
            AgentEvent::Mutation(mutation) => {
                // Every check that finished before this edit is now stale; the
                // pane keeps it and says so rather than deleting the evidence.
                self.edit_serial = self.edit_serial.saturating_add(1);
                // The screen keeps the record even without a session store:
                // the change inspector proves authorship from it, and a test
                // or an unsaved session still needs that proof.
                let record = EditRecord {
                    path: mutation.path.clone(),
                    before_sha: mutation.before_sha.clone(),
                    after_sha: mutation.after_sha.clone(),
                    before_text: mutation.before_text.clone(),
                };
                if std::mem::take(&mut self.undo_fresh) {
                    self.undoable.clear();
                }
                self.undoable.push(record.clone());
                self.turn_edits.push(record);
                let call_id = self.journal_pending.last().cloned();
                let (Some(call_id), Some(store), Some(session)) =
                    (call_id, &self.sessions, &self.session)
                else {
                    return;
                };
                let path = mutation.path.to_string_lossy();
                if let Err(error) = store.record_edit_fingerprints(
                    session,
                    &call_id,
                    &path,
                    mutation.before_sha.as_deref(),
                    mutation.after_sha.as_deref(),
                    mutation.before_text.as_deref(),
                    mutation.restorable,
                ) {
                    if !self.journal_warned {
                        self.journal_warned = true;
                        self.transcript.push_notice(format!(
                            "warning: the edit journal is not being written: {error}"
                        ));
                    }
                }
            }
            AgentEvent::Usage(usage) => add_usage(&mut self.status.tokens, usage),
            AgentEvent::Notice(text) => self.transcript.push_notice(text),
            AgentEvent::StepLimit { steps } => self
                .transcript
                .push_notice(format!("stopped after {steps} model turns")),
            AgentEvent::Cancelled => {
                self.journal_cancelled_calls();
                self.transcript.end_stream();
                self.transcript.push_notice("cancelled");
                self.status.turn = TurnState::Cancelled;
            }
        }
    }

    /// Put a finished shell call in the checks pane.
    ///
    /// Only `shell` calls become checks: a read or an edit has no process
    /// outcome, and a background start is a process, not a result. A call that
    /// failed before the process existed is kept as `error` with the command it
    /// named, so the pane never loses the attempt.
    fn record_check(
        &mut self,
        name: &str,
        output: &str,
        is_error: bool,
        execution: Option<&CommandOutcome>,
        call_id: Option<&str>,
    ) {
        if name != "shell" {
            return;
        }
        let id = self.next_check_id;
        self.next_check_id = self.next_check_id.saturating_add(1);
        let call = call_id.unwrap_or_default().to_owned();
        if let Some(outcome) = execution {
            self.checks.push(CheckRecord::from_outcome(
                id,
                call,
                outcome,
                output,
                self.edit_serial,
            ));
            self.pending_check = None;
            return;
        }
        let pending = self.pending_check.take();
        if is_error {
            let (command, cwd) =
                pending.unwrap_or_else(|| ("(shell)".to_owned(), PathBuf::from(&self.status.cwd)));
            self.checks.push(CheckRecord::from_error(
                id,
                call,
                command,
                cwd,
                output,
                self.edit_serial,
            ));
        }
    }

    /// Record that the policy needs an answer before a command runs, and ask.
    pub fn request_approval(&mut self, request: ApprovalRequest) {
        self.modal = Some(Modal::Approval(
            ApprovalModal::new(request.clone()).with_boundary(self.approval_boundary(false)),
        ));
        self.pending = Some(request);
        self.status.turn = TurnState::Waiting;
    }

    /// What to say about the boundary under an approval prompt.
    ///
    /// A `!` line runs locally through the host shell whatever the configured
    /// profile is, so the prompt says so rather than implying the sandbox.
    fn approval_boundary(&self, local: bool) -> String {
        if local {
            return "runs on the host as you; `!` does not use the sandbox".to_owned();
        }
        match self.status.execution {
            niki_exec::Profile::Host => {
                "runs on the host; the workspace policy is not a kernel boundary".to_owned()
            }
            niki_exec::Profile::Restricted => {
                "runs in the restricted sandbox: workspace writable, no network".to_owned()
            }
        }
    }

    /// Show a structured question from `request_user_input` and wait for one
    /// answer.
    pub fn request_question(&mut self, request: AskRequest) {
        self.modal = Some(Modal::Question(QuestionModal::new(request.clone())));
        self.question = Some(request);
        self.status.turn = TurnState::Waiting;
    }

    /// Fold the end of a turn into the screen, then start the first queued
    /// prompt.
    ///
    /// Returns the prompt the host must hand to the worker, when one was
    /// queued and the turn ended normally. A cancelled turn discards its queue
    /// before it gets here, and a failed one leaves the queue on screen for the
    /// person to decide about.
    pub fn finish(&mut self, result: Result<RunOutcome, String>) -> Option<Command> {
        self.pending = None;
        self.question = None;
        self.transcript.end_stream();
        let elapsed = self.turn_clock.take().map(|at| at.elapsed());
        let ran = self.turn_start.is_some();
        let closing = match &result {
            Ok(outcome) if is_cancelled(&outcome.stop) => {
                self.status.turn = TurnState::Cancelled;
                self.closing_line(TurnResult::Stopped, elapsed, Some(outcome), None)
            }
            Ok(outcome) => {
                self.status.turn = TurnState::Idle;
                self.closing_line(TurnResult::Done, elapsed, Some(outcome), None)
            }
            Err(message) => {
                self.transcript
                    .push_error(format!("the turn failed: {message}"));
                self.status.turn = TurnState::Failed;
                self.closing_line(TurnResult::Failed, elapsed, None, Some(message))
            }
        };
        if ran {
            if result.is_err() {
                self.transcript.push_failed_summary(closing);
            } else {
                self.transcript.push_summary(closing);
            }
            self.finish_journal(&result);
        }
        self.persist_turn();
        if self.status.turn == TurnState::Idle {
            if let Some(prompt) = self.queued.pop_front() {
                return Some(self.begin_turn(prompt, Vec::new()));
            }
        }
        None
    }

    /// The words that close a turn, from what the run reported.
    fn closing_line(
        &self,
        result: TurnResult,
        elapsed: Option<Duration>,
        outcome: Option<&RunOutcome>,
        failure: Option<&String>,
    ) -> String {
        TurnSummary {
            result,
            elapsed,
            output_tokens: outcome.map_or(0, |outcome| outcome.usage.output_tokens),
            files: self.turn_files.len(),
            tool_calls: outcome.map_or(0, |outcome| outcome.tool_calls),
            failure: failure.cloned(),
        }
        .line(self.separator())
    }

    /// Enter and its modifiers: send, queue, add a line, or steer.
    ///
    /// A turn in flight changes what the keys mean: Enter queues the draft for
    /// when the turn ends, and Alt+Enter or Ctrl+Enter hands it to the turn that
    /// is running. With nothing running they keep their composer meanings.
    fn enter(&mut self, modifiers: KeyModifiers) -> Option<Command> {
        if modifiers.is_empty()
            && self.composer.is_empty()
            && self.completion.is_none()
            && self.workspace.open
            && self.workspace.focus == Pane::Rail
        {
            return self.activate_rail();
        }
        if modifiers.is_empty()
            && self.composer.is_empty()
            && self.completion.is_none()
            && self.workspace.open
            && self.workspace.inspector_open
            && self.workspace.focus == Pane::Inspector
        {
            self.open_context_actions();
            return None;
        }
        if modifiers.intersects(KeyModifiers::ALT | KeyModifiers::CONTROL) {
            if self.status.turn.is_busy() {
                return self.steer();
            }
            self.composer.newline();
            self.history.reset();
            return None;
        }
        if modifiers.contains(KeyModifiers::SHIFT) {
            self.composer.newline();
            self.history.reset();
            return None;
        }
        self.submit()
    }

    /// Esc, Esc: the first keeps its meaning, the second restores the prompt
    /// the composer sent last.
    fn escape(&mut self) -> Option<Command> {
        if self.completion.is_some() {
            self.completion_closed = Some(self.composer.text().to_owned());
            self.completion = None;
            return None;
        }
        if !self.composer.is_empty() {
            self.composer.clear();
            self.pastes.clear();
            self.images.clear();
            self.history.reset();
            self.last_escape = None;
            return None;
        }
        let now = Instant::now();
        if self.status.turn == TurnState::Working {
            self.queued.clear();
            self.last_escape = Some(now);
            return Some(Command::Cancel);
        }
        if self
            .last_escape
            .is_some_and(|first| now.duration_since(first) < BACKTRACK_WINDOW)
        {
            self.last_escape = None;
            return self.backtrack();
        }
        self.last_escape = Some(now);
        None
    }

    /// Put the newest prompt back in the composer and drop what answered it.
    ///
    /// The view and the agent's history lose the prompt; the session store is
    /// left alone, because a turn that was already saved is still a turn that
    /// happened.
    fn backtrack(&mut self) -> Option<Command> {
        let Some(index) = self.transcript.last_user() else {
            self.transcript
                .push_notice("there is no earlier prompt to restore");
            return None;
        };
        let prompt = self.transcript.rows()[index].text.clone();
        self.transcript.truncate(index);
        self.turn_start = None;
        self.set_draft(&prompt);
        self.history.reset();
        self.scroll.reset();
        Some(Command::Rewind)
    }

    /// Run the command the open list highlights when the draft is still a
    /// fragment of it.
    ///
    /// Typing `/con` and pressing Enter runs `/connect`: the list already says
    /// which command the fragment means, so asking for a second keystroke would
    /// be bookkeeping. A draft with an argument is sent as typed, and an exact
    /// name is left alone.
    fn adopt_completion(&mut self, text: &str) -> String {
        if text.chars().any(char::is_whitespace) {
            return text.to_owned();
        }
        let Some(completion) = self.completion.as_ref() else {
            return text.to_owned();
        };
        if completion.selected_by_description() {
            return text.to_owned();
        }
        let selected = completion.selected().name;
        if selected == text {
            return text.to_owned();
        }
        self.set_draft(selected);
        self.completion = None;
        selected.to_owned()
    }

    fn submit(&mut self) -> Option<Command> {
        self.expand_pastes();
        if self.clean_draft() {
            return None;
        }
        let text = self.composer.text().trim().to_owned();
        if text.is_empty() {
            return None;
        }
        if let Some(command) = text.strip_prefix('!') {
            return self.passthrough(command.trim().to_owned());
        }
        if text.starts_with('/') {
            self.history.reset();
            let text = self.adopt_completion(&text);
            return self.slash(&text);
        }
        if self.status.turn.is_busy() {
            if self.has_attached(&text) {
                self.transcript.push_notice(
                    "an attached image waits for the running turn; press enter again when it ends",
                );
                return None;
            }
            return self.queue(text);
        }
        self.history.record(&text);
        let images = self.take_images(&text);
        self.evidence.clear();
        Some(self.begin_turn(text, images))
    }

    /// Whether any attached image still has its chip in the draft.
    fn has_attached(&self, text: &str) -> bool {
        self.images
            .iter()
            .any(|entry| text.contains(&image_chip(entry.number, &entry.image.name)))
    }

    /// Put collapsed pastes back into the draft, in the order their chips sit.
    fn expand_pastes(&mut self) {
        if self.pastes.is_empty() {
            return;
        }
        let mut text = self.composer.text().to_owned();
        for (index, pasted) in self.pastes.iter().enumerate() {
            let chip = paste_chip(index + 1, pasted);
            if text.contains(&chip) {
                text = text.replacen(&chip, pasted, 1);
            }
        }
        self.pastes.clear();
        self.set_draft(&text);
    }

    /// Strip invisible characters from the draft before it can be sent.
    ///
    /// A tag character or a bidi override is invisible, survives a paste and
    /// carries an instruction nobody read. The cleaned text goes back into the
    /// composer with a notice, and the send waits for the next Enter: what the
    /// model receives is what the person can see. Returns whether the draft was
    /// rewritten, in which case nothing is sent this time.
    fn clean_draft(&mut self) -> bool {
        let (cleaned, removed) = niki_render::strip_invisible(self.composer.text());
        if removed == 0 {
            return false;
        }
        self.composer.clear();
        self.composer.insert_str(&cleaned);
        self.transcript.push_notice(format!(
            "removed {}; press enter again to send",
            plural(removed, "invisible character")
        ));
        true
    }

    /// Hold a prompt until the turn in flight ends.
    fn queue(&mut self, text: String) -> Option<Command> {
        self.composer.clear();
        self.evidence.clear();
        self.history.record(&text);
        self.queued.push_back(text);
        self.scroll.reset();
        None
    }

    /// Hand the draft to the running turn, without starting another one.
    fn steer(&mut self) -> Option<Command> {
        self.expand_pastes();
        if self.clean_draft() {
            return None;
        }
        let text = self.composer.text().trim().to_owned();
        if text.is_empty() {
            return None;
        }
        self.composer.clear();
        self.evidence.clear();
        self.history.reset();
        self.transcript.push_user(text.clone());
        self.scroll.reset();
        Some(Command::Steer(text))
    }

    /// Run a `!` line locally under the same policy a shell call obeys.
    fn passthrough(&mut self, command: String) -> Option<Command> {
        if self.status.turn.is_busy() {
            self.transcript
                .push_notice("! waits until the turn finishes; press ctrl+c to stop it");
            return None;
        }
        self.composer.clear();
        self.history.reset();
        if command.is_empty() {
            return None;
        }
        match decide(self.status.mode, &self.allow, &command) {
            Decision::Allow => Some(self.start_shell(command)),
            Decision::Ask if self.session_allow.permits(&command) => {
                Some(self.start_shell(command))
            }
            Decision::Ask if self.approver => {
                self.local_shell = Some(command.clone());
                self.modal = Some(Modal::Approval(
                    ApprovalModal::new(ApprovalRequest::command(command, self.status.mode))
                        .with_boundary(self.approval_boundary(true)),
                ));
                None
            }
            Decision::Ask => {
                let message = format!(
                    "refused: `{command}` needs approval and this run has nobody to ask \
                     (mode: {}). Set the mode to auto, add the command to the allow-list, \
                     or run it yourself.",
                    self.status.mode.label()
                );
                self.refuse_shell(&command, &message);
                None
            }
            Decision::Deny => {
                self.refuse_shell(&command, &format!("refused by policy: `{command}`"));
                None
            }
        }
    }

    /// Record a shell line a person asked for, in the shape the model's calls
    /// leave, and ask the host to run it.
    fn start_shell(&mut self, command: String) -> Command {
        let arguments = shell_arguments(&command);
        self.transcript.push_tool_call("shell", &arguments);
        self.scroll.reset();
        Command::Shell(command)
    }

    /// Record a `!` line that never ran, the way a refused tool call reads.
    fn refuse_shell(&mut self, command: &str, message: &str) {
        let arguments = shell_arguments(command);
        self.transcript.push_tool_call("shell", &arguments);
        self.transcript.push_tool_result("shell", message, true);
        self.scroll.reset();
    }

    /// Answer a `!` command's own approval question.
    fn local_answer(&mut self, command: String, answer: Approval) -> Option<Command> {
        match answer {
            Approval::Once => Some(self.start_shell(command)),
            Approval::Always => {
                self.session_allow.add(&command);
                Some(self.start_shell(command))
            }
            Approval::Deny => {
                self.refuse_shell(&command, &format!("refused: `{command}` was not approved"));
                None
            }
        }
    }

    /// Record a prompt as the turn in flight and hand it to the host.
    fn begin_turn(&mut self, text: String, images: Vec<Image>) -> Command {
        self.composer.clear();
        self.images.clear();
        self.last_escape = None;
        self.turn_start = Some(self.transcript.rows().len());
        self.turn_files.clear();
        self.pending_file = None;
        self.turn_edits.clear();
        self.undo_fresh = true;
        self.changes = None;
        self.workspace.expanded = None;
        self.begin_journal(&text, images.len());
        self.transcript.push_user(text.clone());
        self.scroll.reset();
        self.status.turn = TurnState::Working;
        self.spinner = 0;
        self.turn_images = images.clone();
        // The note reaches the model only; the row and the journal keep what
        // the person typed.
        let text = match self.model_note.take() {
            Some(note) => format!("{note}\n\n{text}"),
            None => text,
        };
        if images.is_empty() {
            Command::Submit(text)
        } else {
            Command::SubmitImages { text, images }
        }
    }

    /// Take the next journal turn number and record the prompt durably.
    ///
    /// The journal is the canonical record of the turn; the transcript rows
    /// are the screen's copy, and a clipped row must not be what a restart
    /// reads back.
    fn begin_journal(&mut self, prompt: &str, images: usize) {
        self.journal_turn = match (&self.sessions, &self.session) {
            (Some(store), Some(session)) => store.next_turn(session).unwrap_or(1),
            _ => 1,
        };
        self.journal_calls = 0;
        self.journal_pending.clear();
        self.journal_warned = false;
        let payload = serde_json::json!({
            "prompt": niki_session::bounded_text(prompt),
            "images": images,
        });
        self.journal_event("turn_start", None, None, payload);
    }

    /// Append one canonical journal event, reporting a failed write once.
    fn journal_event(
        &mut self,
        kind: &str,
        call_id: Option<&str>,
        name: Option<&str>,
        payload: serde_json::Value,
    ) {
        let (Some(store), Some(session)) = (&self.sessions, &self.session) else {
            return;
        };
        let text = payload.to_string();
        if let Err(error) =
            store.append_event(session, self.journal_turn, kind, call_id, name, &text)
        {
            if !self.journal_warned {
                self.journal_warned = true;
                self.transcript.push_notice(format!(
                    "warning: the turn journal is not being written: {error}"
                ));
            }
        }
    }

    /// Close the journal for a turn that has stopped.
    fn finish_journal(&mut self, result: &Result<RunOutcome, String>) {
        self.journal_cancelled_calls();
        let reason = match result {
            Ok(outcome) if is_cancelled(&outcome.stop) => "cancelled",
            Ok(_) => "end_turn",
            Err(_) => "error",
        };
        let steps = result.as_ref().ok().map_or(0, |outcome| outcome.steps);
        let tool_calls = result.as_ref().ok().map_or(0, |outcome| outcome.tool_calls);
        let payload = serde_json::json!({
            "reason": reason,
            "steps": steps,
            "tool_calls": tool_calls,
        });
        self.journal_event("turn_end", None, None, payload);
    }

    /// Say when the newest journaled turn stopped mid-call.
    ///
    /// The store cannot know whether the process that started the call actually
    /// ran it, so a resumed turn reports the unknown instead of replaying it.
    fn warn_unfinished(&mut self) {
        let names = {
            let (Some(store), Some(session)) = (&self.sessions, &self.session) else {
                return;
            };
            match store.unfinished_calls(session) {
                Ok(calls) if !calls.is_empty() => {
                    let mut names: Vec<String> =
                        calls.iter().filter_map(|call| call.name.clone()).collect();
                    if names.is_empty() {
                        names.push("a tool call".to_owned());
                    }
                    Some(names.join(", "))
                }
                _ => None,
            }
        };
        if let Some(names) = names {
            self.transcript.push_notice(format!(
                "the previous turn stopped during {names}; its outcome is unknown, so nothing was replayed"
            ));
        }
    }

    /// Record that a tool start has no observed ending.
    fn journal_cancelled_calls(&mut self) {
        for call_id in std::mem::take(&mut self.journal_pending) {
            let payload = serde_json::json!({ "cancelled": true });
            self.journal_event("tool_end", Some(&call_id), None, payload);
        }
    }

    /// The rest of an earlier prompt, when the draft is the start of one.
    ///
    /// `None` while the command list is open, when the cursor is not at the end
    /// of the draft, or when history has nothing that extends it.
    #[must_use]
    pub fn inline_suggestion(&self) -> Option<String> {
        if self.completion.is_some() {
            return None;
        }
        let text = self.composer.text();
        let (row, column) = self.composer.row_col();
        if row != 0 || column != text.chars().count() {
            return None;
        }
        self.history.suffix_for(text)
    }

    /// Tab: finish the command list, else take the history suggestion.
    fn tab(&mut self) -> Option<Command> {
        if self.completion.is_some() {
            return self.complete();
        }
        if let Some(suffix) = self.inline_suggestion() {
            self.composer.insert_str(&suffix);
            self.history.reset();
        }
        None
    }

    /// Tab: put the highlighted command in the draft, ready for its argument.
    fn complete(&mut self) -> Option<Command> {
        let completion = self.completion.as_ref()?;
        let completed = completion.completed();
        self.composer.clear();
        self.composer.insert_str(&completed);
        self.history.reset();
        None
    }

    /// Up: the list takes it first, then the history, then the composer cursor.
    fn up(&mut self) {
        if let Some(completion) = self.completion.as_mut() {
            completion.up();
            return;
        }
        // A draft over the composer is never replaced: what is waiting behind
        // the turn is only taken back into an empty one.
        if self.composer.is_empty() {
            if let Some(prompt) = self.queued.pop_back() {
                self.set_draft(&prompt);
                self.history.reset();
                return;
            }
        }
        let browsing = self.history.is_browsing();
        let single_line = self.composer.line_count() == 1;
        if self.composer.is_empty() || (browsing && single_line) {
            let current = self.composer.text().to_owned();
            if let Some(prompt) = self.history.older(&current) {
                self.set_draft(&prompt);
            }
            return;
        }
        self.composer.up();
        self.history.reset();
    }

    /// Down: the list takes it first, then the history, then the cursor.
    fn down(&mut self) {
        if let Some(completion) = self.completion.as_mut() {
            completion.down();
            return;
        }
        let single_line = self.composer.line_count() == 1;
        if self.history.is_browsing() && single_line {
            if let Some(prompt) = self.history.newer() {
                self.set_draft(&prompt);
            }
            return;
        }
        self.composer.down();
        self.history.reset();
    }

    fn set_draft(&mut self, text: &str) {
        self.composer.clear();
        if !text.is_empty() {
            self.composer.insert_str(text);
        }
    }

    /// The key an unsent draft is filed under: the session it was typed in, or
    /// the empty string while this session has no id yet.
    fn draft_key(&self) -> String {
        self.session
            .as_ref()
            .map(|id| id.as_str().to_owned())
            .unwrap_or_default()
    }

    /// File the composer's text under the session being left.
    ///
    /// A blank draft is removed rather than stored, so the map holds only what
    /// a person would be sorry to lose. Past the cap the oldest key goes; the
    /// draft being filed is never the one dropped.
    fn stash_draft(&mut self) {
        let key = self.draft_key();
        let text = self.composer.text().to_owned();
        if text.trim().is_empty() {
            self.drafts.remove(&key);
            return;
        }
        if self.drafts.len() >= DRAFT_SESSIONS && !self.drafts.contains_key(&key) {
            if let Some(oldest) = self.drafts.keys().next().cloned() {
                self.drafts.remove(&oldest);
            }
        }
        self.drafts.insert(key, text);
    }

    /// Put the draft filed for the session being opened back in the composer.
    ///
    /// A session with nothing filed starts empty rather than inheriting what
    /// was typed somewhere else. Chips from the old draft go with it.
    fn restore_draft(&mut self) {
        let key = self.draft_key();
        let text = self.drafts.get(&key).cloned().unwrap_or_default();
        self.pastes.clear();
        self.images.clear();
        self.set_draft(&text);
        self.history.reset();
    }

    /// Take back what the editor left: the new draft, or the reason the old
    /// one stays.
    ///
    /// The text replaces the draft rather than joining it, and [`Self::set_draft`]
    /// leaves the cursor after the last character, so the person can keep
    /// typing or send it straight away.
    pub fn finish_edit(&mut self, result: Result<String, String>) {
        match result {
            Ok(text) => {
                self.set_draft(&text);
                self.last_escape = None;
                self.history.reset();
                self.refresh_completion();
            }
            Err(message) => self.transcript.push_notice(message),
        }
    }

    /// Recompute the command list from the draft, keeping a highlight the
    /// person moved on the command it is on while that one is still listed.
    ///
    /// A highlight on the first row is the list's default rather than a
    /// choice, so when the first row changes the narrowed list starts on its
    /// own first row instead of pinning a command that is merely still
    /// matched.
    fn refresh_completion(&mut self) {
        let draft = self.composer.text();
        if self.completion_closed.as_deref() == Some(draft) {
            self.completion = None;
            return;
        }
        self.completion_closed = None;
        let selected = self
            .completion
            .as_ref()
            .filter(|completion| completion.selected_index() > 0)
            .map(|completion| completion.selected().name);
        self.completion = Completion::of(draft, &self.usage);
        if let (Some(completion), Some(name)) = (self.completion.as_mut(), selected) {
            completion.reselect(name);
        }
    }

    /// Copy the newest answer to the terminal clipboard, or say why not.
    fn copy(&mut self) -> Option<Command> {
        let answer = self
            .transcript
            .rows()
            .iter()
            .rev()
            .find(|row| row.kind == RowKind::Assistant)
            .map(|row| row.text.clone());
        let Some(answer) = answer else {
            self.transcript.push_notice("no answer to copy yet");
            return None;
        };
        let characters = answer.chars().count();
        if !self.clipboard {
            self.transcript.push_notice(format!(
                "copy: {characters} characters (clipboard disabled)"
            ));
            return None;
        }
        self.transcript
            .push_notice(format!("copy: {characters} characters"));
        Some(Command::Copy(answer))
    }

    fn slash(&mut self, text: &str) -> Option<Command> {
        let parked = if matches!(niki_commands::parse(text), Ok(SlashCommand::Park(_))) {
            let images: Vec<Image> = self.images.iter().map(|held| held.image.clone()).collect();
            Some((
                self.composer.text().to_owned(),
                self.composer.cursor(),
                images,
            ))
        } else {
            None
        };
        // `/receipt` is run from the palette over a draft that is still in the
        // composer. A typed `/receipt` is the whole draft, so there is nothing
        // to put back; a marker, not an empty string, tells the two apart.
        let receipt = (matches!(niki_commands::parse(text), Ok(SlashCommand::Receipt))
            && self.composer.text().trim() != text.trim())
        .then(|| (self.composer.text().to_owned(), self.composer.cursor()));
        // `/recipe save` stores the draft the palette replaced, and `/recipe
        // <name>` has to see that draft to refuse overwriting it.
        let recipe = (matches!(niki_commands::parse(text), Ok(SlashCommand::Recipe(_)))
            && self.composer.text().trim() != text.trim())
        .then(|| (self.composer.text().to_owned(), self.composer.cursor()));
        self.composer.clear();
        let command = match niki_commands::parse(text) {
            Ok(command) => {
                if let Some(info) = text
                    .split_whitespace()
                    .next()
                    .and_then(niki_commands::canonical)
                {
                    self.usage.record(info.name);
                }
                command
            }
            Err(error) => {
                self.transcript.push_notice(error.to_string());
                return None;
            }
        };
        match command {
            SlashCommand::Mode(mode) => {
                self.status.mode = mode;
                self.transcript
                    .push_notice(format!("approval mode: {}", mode.label()));
                Some(Command::Mode(mode))
            }
            SlashCommand::Quit => {
                self.queued.clear();
                Some(Command::Quit)
            }
            SlashCommand::Help => {
                self.open_help();
                None
            }
            SlashCommand::Theme(name) => {
                self.theme(name.as_deref());
                None
            }
            SlashCommand::Model(Some(spec)) => Some(Command::SelectModel(spec)),
            SlashCommand::Model(None) => {
                self.open_models();
                None
            }
            SlashCommand::Skills => {
                self.show_skills();
                None
            }
            SlashCommand::Status => {
                self.open_status();
                None
            }
            SlashCommand::Init => {
                if self.refuse_while_busy("/init") {
                    return None;
                }
                match niki_config::instructions::write_scaffold(Path::new(&self.status.cwd)) {
                    Ok(outcome) => self.transcript.push_notice(outcome.message()),
                    Err(error) => self
                        .transcript
                        .push_error(format!("could not write AGENTS.md: {error}")),
                }
                self.refresh_system
                    .as_ref()
                    .map(|refresh| Command::RefreshSystem(refresh()))
            }
            SlashCommand::Clear => self.clear_session("/clear"),
            SlashCommand::New => self.clear_session("/new"),
            SlashCommand::Connect => {
                match &self.config {
                    Some(config) => {
                        self.modal = Some(Modal::Connect(ConnectModal::new(config)));
                    }
                    None => self.transcript.push_notice(
                        "connect needs a configuration file; start niki with --config",
                    ),
                }
                None
            }
            SlashCommand::Settings => {
                self.open_settings();
                None
            }
            SlashCommand::Recap => {
                if self.refuse_while_busy("/recap") {
                    return None;
                }
                self.status.turn = TurnState::Working;
                Some(Command::Recap)
            }
            SlashCommand::Preview(argument) => {
                let rest = argument.as_deref().map(str::trim).unwrap_or("");
                match rest {
                    "" => {
                        let line = match (&self.preview_screenshot, &self.preview_capture) {
                            (Some(shot), _) => format!(
                                "last shot: {}x{} · {} · /preview attach-image puts it in the draft; \
                                 /preview compare reads it against the previous shot",
                                shot.width, shot.height, shot.url
                            ),
                            (None, Some(capture)) => format!(
                                "last capture: {} ({}) · {} · /preview attach puts it in the draft",
                                capture.title, capture.url, capture.capture_id
                            ),
                            (None, None) => "usage: /preview <url> reads a page's structure; \
                                 /preview shot <url> [--selector <css>] takes a PNG; \
                                 /preview attach and attach-image put the last result in the draft"
                                .to_owned(),
                        };
                        self.transcript.push_notice(line);
                        None
                    }
                    "attach" => {
                        self.attach_preview();
                        None
                    }
                    "attach-image" => {
                        self.attach_screenshot();
                        None
                    }
                    "compare" => {
                        self.compare_screenshots();
                        None
                    }
                    "shot" => {
                        self.transcript.push_notice(
                            "usage: /preview shot <url> [--selector <css>] takes a PNG of the viewport \
                             or of one element",
                        );
                        None
                    }
                    rest if rest.starts_with("shot ") => {
                        let (url, selector) = split_shot(&rest["shot ".len()..]);
                        if url.is_empty() {
                            self.transcript
                                .push_notice("usage: /preview shot <url> [--selector <css>]");
                            return None;
                        }
                        self.status.turn = TurnState::Working;
                        Some(Command::Screenshot {
                            url: url.to_owned(),
                            selector: selector.map(str::to_owned),
                        })
                    }
                    url => {
                        self.status.turn = TurnState::Working;
                        Some(Command::Preview(url.to_owned()))
                    }
                }
            }
            SlashCommand::Ps => self.list_processes(),
            SlashCommand::Stop(id) => self.stop_process(id.as_deref()),
            SlashCommand::Compact => {
                if self.refuse_while_busy("/compact") {
                    return None;
                }
                self.status.turn = TurnState::Working;
                Some(Command::Compact)
            }
            SlashCommand::Context => {
                if self.refuse_while_busy("/context") {
                    return None;
                }
                self.status.turn = TurnState::Working;
                Some(Command::Context)
            }
            SlashCommand::Diff(argument) => {
                self.show_diff(argument.as_deref());
                None
            }
            SlashCommand::Resume(target) => self.resume(target.as_deref()),
            SlashCommand::Threads => {
                self.open_threads();
                None
            }
            SlashCommand::Fork(target) => self.fork_session(target.as_deref()),
            SlashCommand::Archive(target) => self.archive_session(target.as_deref()),
            SlashCommand::Export(path) => {
                if self.refuse_while_busy("/export") {
                    return None;
                }
                let line = match (&self.sessions, &self.session) {
                    (Some(store), Some(session)) => match niki_session::export::write(
                        store,
                        session,
                        Path::new(&self.status.cwd),
                        path.as_deref(),
                    ) {
                        Ok(written) => format!("wrote {}", written.display()),
                        Err(error) => error.to_string(),
                    },
                    _ => "no session is saved in this build".to_owned(),
                };
                self.transcript.push_notice(line);
                None
            }
            SlashCommand::Review(path) => {
                if self.refuse_while_busy("/review") {
                    return None;
                }
                let title = self.review_title();
                let session = self.session_id().unwrap_or("unsaved").to_owned();
                let home = std::env::var("HOME").ok();
                let anchor_state = match &self.changes {
                    Some(changes) => self.workspace.anchor_state(changes).word(),
                    None => "not pinned",
                };
                let data = review::Review {
                    title: &title,
                    session: &session,
                    root: &self.status.cwd,
                    model: &self.status.model,
                    mode: self.status.mode.label(),
                    writes: self.status.writes.label(),
                    version: env!("CARGO_PKG_VERSION"),
                    scope: self.changes.as_ref().map(|changes| changes.scope.label()),
                    changes: self.changes.as_ref(),
                    anchor: self.workspace.anchor.as_ref(),
                    anchor_state,
                    checks: &self.checks,
                    edit_serial: self.edit_serial,
                    decision: self
                        .pending
                        .as_ref()
                        .map(|pending| pending.command.as_str()),
                    home: home.as_deref(),
                };
                let line = match path {
                    Some(raw) => {
                        match review::write(&data, Path::new(&self.status.cwd), Some(&raw)) {
                            Ok(written) => format!("wrote {}", written.display()),
                            Err(error) => error.to_string(),
                        }
                    }
                    None => {
                        let text = review::render(&data);
                        let total = text.lines().count();
                        let mut preview: String =
                            text.lines().take(80).collect::<Vec<_>>().join("\n");
                        if total > 80 {
                            preview.push_str(&format!(
                                "\n... ({} more lines; /review <path> writes the whole summary)",
                                total - 80
                            ));
                        }
                        preview
                    }
                };
                self.transcript.push_notice(line);
                None
            }
            SlashCommand::Rename(title) => {
                if self.refuse_while_busy("/rename") {
                    return None;
                }
                let line = match (&self.sessions, &self.session) {
                    (Some(store), Some(session)) => match title.as_deref() {
                        Some(raw) => match store.set_title(session, Some(raw)) {
                            Ok(Some(title)) => format!("renamed to {title}"),
                            Ok(None) => "title cleared".to_owned(),
                            Err(error) => format!("could not rename the session: {error}"),
                        },
                        None => match store.title(session) {
                            Ok(Some(title)) => title,
                            Ok(None) => "untitled".to_owned(),
                            Err(error) => format!("could not read the session title: {error}"),
                        },
                    },
                    _ => "no session is saved in this build".to_owned(),
                };
                self.transcript.push_notice(line);
                None
            }
            SlashCommand::Image(argument) => {
                match argument {
                    Some(path) => match attach::from_path(Path::new(&path)) {
                        Ok(image) => self.attach(image),
                        Err(error) => self.transcript.push_notice(error.to_string()),
                    },
                    None => {
                        let line = self.attachment_line().unwrap_or_else(|| {
                            "no images attached; try /image <path>, paste one, or drag a file in"
                                .to_owned()
                        });
                        self.transcript.push_notice(line);
                    }
                }
                None
            }
            SlashCommand::Mcp => {
                self.list_mcp();
                None
            }
            SlashCommand::ContextDoctor => {
                if self.refuse_while_busy("/context-doctor") {
                    return None;
                }
                self.status.turn = TurnState::Working;
                Some(Command::Audit)
            }
            SlashCommand::Docs => {
                self.transcript.push_notice(
                    "documentation: https://github.com/RavaniRoshan/niki-agent/tree/niki-agent/docs/niki",
                );
                None
            }
            SlashCommand::Feedback => {
                self.transcript
                    .push_notice("issues: https://github.com/RavaniRoshan/niki-agent/issues");
                None
            }
            SlashCommand::Takes(argument) => {
                self.takes_command(argument.as_deref());
                None
            }
            SlashCommand::Undo => {
                if self.refuse_while_busy("/undo") {
                    return None;
                }
                self.undo();
                None
            }
            SlashCommand::Update => {
                if self.refuse_while_busy("/update") {
                    return None;
                }
                self.status.turn = TurnState::Working;
                Some(Command::Update)
            }
            SlashCommand::Copy => self.copy(),
            SlashCommand::Editor => Some(Command::EditPrompt),
            SlashCommand::Cost => {
                self.show_cost();
                None
            }
            SlashCommand::Debug => {
                self.show_diagnostics();
                None
            }
            SlashCommand::Receipt => {
                if let Some((draft, cursor)) = receipt {
                    self.composer.restore_draft(&draft, cursor);
                }
                self.open_receipt();
                None
            }
            SlashCommand::Recipe(target) => {
                if let Some((draft, cursor)) = recipe {
                    self.composer.restore_draft(&draft, cursor);
                }
                self.recipe(target.as_deref());
                None
            }
            SlashCommand::Tools => {
                self.list_tools();
                None
            }
            SlashCommand::Version => {
                self.version();
                None
            }
            SlashCommand::Workspace => {
                self.toggle_workspace();
                None
            }
            SlashCommand::Tour => {
                self.show_tour();
                None
            }
            SlashCommand::Park(name) => {
                let (text, cursor, images) = parked.unwrap_or_default();
                self.park_draft(name.as_deref(), &text, cursor, &images);
                None
            }
            SlashCommand::Drafts => {
                self.open_drafts();
                None
            }
            SlashCommand::WhatsNew => {
                self.show_whats_new();
                None
            }
        }
    }

    /// `/tour`: the five-step map of the workspace review loop.
    ///
    /// One notice per step, so a narrow terminal wraps each line on its own
    /// rather than folding the whole tour into one paragraph.
    fn show_tour(&mut self) {
        for line in [
            "tour: five steps through the workspace, starting from a task",
            "1. describe a task in the composer. / lists commands; F5 opens the workspace",
            "2. F6 moves focus between the conversation and the inspector",
            "3. F4 opens Changes; F3 switches this turn / working tree; F8 pins a hunk; F9 attaches it",
            "4. Alt+Enter steers the running turn with what is attached; Enter queues it for the next",
            "5. F11 checks, F12 processes, Ctrl+X stops the selected one. Esc closes overlays",
            "keep work: /park and /drafts set a draft aside; /recipe keeps an instruction with its check command",
            "send and return: /receipt lists what will send; /resume reopens the last visit",
            "more: /review exports a summary, /preview inspects a local page, /help has every key",
        ] {
            self.transcript.push_notice(line);
        }
    }

    /// `/whats-new`: the release's user-visible additions, in one screen.
    fn show_whats_new(&mut self) {
        for line in [
            "what's new: the workspace, review and checks are the headline additions",
            "- workspace layout: conversation, project rail and inspector side by side (F5)",
            "- live hunk review: pin a change with F8 and steer the running turn with Alt+Enter",
            "- checks that stay honest: a command's exit code is never painted green as a passing test",
            "- /review writes a local Markdown summary of the chosen changes and checks",
            "- /receipt lists what the draft will send; /recipe keeps an instruction with its check command",
            "- /resume reopens the last visit; /park and /drafts set a draft aside with its caret and images",
            "- /preview inspects a local dev page in a headless browser, on request only",
            "the full record is in CHANGELOG.md under Unreleased",
        ] {
            self.transcript.push_notice(line);
        }
    }

    /// `/clear`: empty the view and start a session of its own.
    /// Store the provider's credential and default model, then switch to it.
    ///
    /// The key goes to `credentials.toml` beside the configuration; everything
    /// else is a line edit of `config.toml` itself. Both land before the screen
    /// reports success, so a failed write leaves the session unchanged.
    fn apply_connect(&mut self, request: ConnectRequest) -> Option<Command> {
        let (Some(config), Some(path)) = (&self.config, &self.config_path) else {
            self.transcript
                .push_error("connect needs a configuration file; start niki with --config");
            return None;
        };
        let name = if request.name == "custom" {
            unique_connect_name(config)
        } else {
            request.name.clone()
        };

        if let Some(key) = &request.key {
            let keys = niki_config::credentials::path_for(path);
            if let Err(error) = niki_config::credentials::set(&keys, &name, key) {
                self.transcript
                    .push_error(format!("could not store the key: {error}"));
                return None;
            }
        }

        let mut text = std::fs::read_to_string(path).unwrap_or_default();
        if let Some(base) = &request.base_url {
            let protocol = match request.protocol {
                Protocol::Anthropic => "anthropic",
                Protocol::OpenAi => "openai",
            };
            text = niki_config::edit::set_provider(&text, &name, base, protocol, request.keyless);
        }
        let spec = format!("{name}:{}", request.model);
        text = niki_config::edit::set_default_model(&text, &spec);

        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(error) = std::fs::create_dir_all(parent) {
                    self.transcript
                        .push_error(format!("could not create {}: {error}", parent.display()));
                    return None;
                }
            }
        }
        if let Err(error) = std::fs::write(path, &text) {
            self.transcript
                .push_error(format!("could not write {}: {error}", path.display()));
            return None;
        }

        match Config::load(path) {
            Ok(reloaded) => {
                self.models = ModelPicker::from_config(&reloaded);
                self.config = Some(reloaded);
            }
            Err(error) => self.transcript.push_error(format!(
                "the configuration was written but does not read back: {error}"
            )),
        }
        self.status.model.clone_from(&spec);
        self.transcript
            .push_notice(format!("connected {name}; the default model is {spec}"));
        Some(Command::SelectModel(spec))
    }

    fn clear_session(&mut self, name: &str) -> Option<Command> {
        if self.refuse_while_busy(name) {
            return None;
        }
        self.transcript.clear();
        self.pastes.clear();
        self.images.clear();
        self.attach_serial = 0;
        self.evidence.clear();
        self.scroll.reset();
        self.turn_start = None;
        self.queued.clear();
        self.new_session();
        self.transcript.push_notice("started a fresh session");
        Some(Command::ClearApprovals)
    }

    /// Fold the view after the agent reported a real compaction.
    ///
    /// The view changes only when the agent replaced something. A provider
    /// failure leaves every row in place and prints an error line.
    pub fn compacted(&mut self, result: Result<Compaction, String>, fallback: bool) {
        self.status.turn = TurnState::Idle;
        match result {
            Ok(compaction) if compaction.replaced > 0 => {
                let dropped = self.transcript.fold(COMPACT_KEEP_ROWS);
                self.scroll.reset();
                let model = if fallback { " without a model" } else { "" };
                self.transcript.push_notice(format!(
                    "compacted {} messages{} into a {} token summary; folded {} earlier rows out of the view",
                    compaction.replaced, model, compaction.summary_tokens, dropped
                ));
            }
            Ok(_) => self.transcript.push_notice("nothing to compact"),
            Err(error) => self
                .transcript
                .push_error(format!("compaction failed: {error}")),
        }
    }

    /// Keep the model's conversation beside the session's rows, so `/resume`
    /// gives back its tool calls and results instead of only the text.
    pub fn keep_history(&mut self, messages: &[niki_agent::Message]) {
        let (Some(store), Some(session)) = (&self.sessions, &self.session) else {
            return;
        };
        if messages.is_empty() {
            return;
        }
        if let Err(error) = niki_agent::history::save(store, session, messages) {
            if !self.journal_warned {
                self.journal_warned = true;
                self.transcript.push_notice(format!(
                    "warning: the conversation was not saved for resume: {error}"
                ));
            }
        }
    }

    /// Print the recap `/recap` asked for, then return to idle.
    ///
    /// The recap is text for the person, not a turn: it is one notice row and
    /// nothing is sent to the agent afterwards.
    pub fn recapped(&mut self, result: Result<String, String>) {
        self.status.turn = TurnState::Idle;
        match result {
            Ok(text) if !text.is_empty() => self.transcript.push_notice(format!("recap: {text}")),
            Ok(_) => self
                .transcript
                .push_notice("nothing to recap yet; send a prompt first"),
            Err(error) => self.transcript.push_error(format!("recap failed: {error}")),
        }
    }

    /// Remember the agent's context report without printing it.
    pub fn set_context(&mut self, report: ContextReport, usage: SessionUsage) {
        self.status.set_context(report, usage);
    }

    /// Print what `/update` found or did, then return to idle.
    ///
    /// A successful install replaced the file this process is running from;
    /// the process keeps running the old image until it is restarted, so the
    /// notice says so.
    pub fn updated(&mut self, result: Result<String, String>) {
        self.status.turn = TurnState::Idle;
        match result {
            Ok(text) => self.transcript.push_notice(text),
            Err(error) => self
                .transcript
                .push_error(format!("update failed: {error}")),
        }
    }

    /// Print what `/preview` found, then return to idle.
    ///
    /// The capture is kept only for `/preview attach`; nothing from the page
    /// reaches the draft or the model without that explicit second action.
    pub fn previewed(&mut self, result: Result<niki_preview::Capture, String>) {
        self.status.turn = TurnState::Idle;
        match result {
            Ok(capture) => {
                let mut line = format!(
                    "preview: {} — {} · {} headings, {} controls, {} console errors · capture {}",
                    capture.title,
                    capture.url,
                    capture.headings.len(),
                    capture.controls.len(),
                    capture.console_errors.len(),
                    capture.capture_id
                );
                if let Some(first) = capture.console_errors.first() {
                    line.push_str(&format!(" · first error: {first}"));
                }
                line.push_str(" · /preview attach puts this outline in the draft");
                self.transcript.push_notice(line);
                self.preview_capture = Some(capture);
            }
            Err(error) => self
                .transcript
                .push_error(format!("preview failed: {error}")),
        }
    }

    /// Put the last capture's outline in the draft, at the caret.
    fn attach_preview(&mut self) {
        let Some(capture) = &self.preview_capture else {
            self.transcript
                .push_notice("no capture yet; run /preview <url> first");
            return;
        };
        let outline = preview_outline(capture);
        self.attach_text(outline);
    }

    /// Report one screenshot and keep it for `/preview attach-image` and
    /// `/preview compare`. Nothing reaches the draft or the model until the
    /// person asks; the previous shot is kept so the next one can be compared.
    pub fn previewed_screenshot(&mut self, result: Result<niki_preview::Screenshot, String>) {
        self.status.turn = TurnState::Idle;
        match result {
            Ok(shot) => {
                let mut line = format!(
                    "preview shot: {}x{} · {} bytes · {} · capture {}",
                    shot.width,
                    shot.height,
                    shot.png.len(),
                    describe_preview_area(&shot.area),
                    shot.capture_id
                );
                line.push_str(
                    " · /preview attach-image adds it to the draft; /preview compare reads it \
                     against the previous shot",
                );
                self.transcript.push_notice(line);
                self.shot_serial = self.edit_serial;
                self.previous_screenshot = self.preview_screenshot.take();
                self.preview_screenshot = Some(shot);
            }
            Err(error) => self
                .transcript
                .push_error(format!("preview shot failed: {error}")),
        }
    }

    /// Attach the last screenshot as an image chip, only on explicit request.
    ///
    /// Whether the endpoint accepts images is not known here, so the notice
    /// says the endpoint decides instead of claiming the model will see it.
    fn attach_screenshot(&mut self) {
        let Some(shot) = self.preview_screenshot.clone() else {
            self.transcript
                .push_notice("no screenshot yet; run /preview shot <url> first");
            return;
        };
        let stale = self.edit_serial != self.shot_serial;
        match Image::from_bytes(format!("preview-{}.png", shot.capture_id), shot.png) {
            Ok(image) => {
                self.attach(image);
                let mut line = format!(
                    "attached the {}x{} preview image; the endpoint decides whether it accepts images",
                    shot.width, shot.height
                );
                if stale {
                    line.push_str(" · stale: the working tree changed since the shot was taken");
                }
                self.transcript.push_notice(line);
            }
            Err(error) => self
                .transcript
                .push_notice(format!("preview image could not be attached: {error}")),
        }
    }

    /// Compare the newest two shots, reporting only what the files show.
    fn compare_screenshots(&mut self) {
        let (Some(before), Some(after)) = (&self.previous_screenshot, &self.preview_screenshot)
        else {
            self.transcript.push_notice(
                "need two screenshots: /preview shot <url> twice, then /preview compare",
            );
            return;
        };
        let comparison = niki_preview::compare(&before.png, &after.png);
        self.transcript
            .push_notice(format!("preview compare: {}", comparison.detail));
    }

    /// Print the report `/context` asked for and remember it.
    /// Print the `/context-doctor` split and return to idle.
    pub fn show_audit(&mut self, audit: niki_agent::ContextAudit) {
        self.status.turn = TurnState::Idle;
        self.transcript.push_notice(format!(
            "context: {} system + {} tool schemas + {} messages = {} tokens across {} tools",
            format_tokens(u64::try_from(audit.system_tokens).unwrap_or(u64::MAX)),
            format_tokens(u64::try_from(audit.tool_schema_tokens).unwrap_or(u64::MAX)),
            format_tokens(u64::try_from(audit.message_tokens).unwrap_or(u64::MAX)),
            format_tokens(u64::try_from(audit.total_tokens()).unwrap_or(u64::MAX)),
            audit.tool_count
        ));
    }

    pub fn show_context(&mut self, report: ContextReport, usage: SessionUsage) {
        self.status.set_context(report, usage);
        self.status.turn = TurnState::Idle;
        self.transcript.push_notice(describe_context(report, usage));
    }

    /// `/resume`: list live saved sessions, or rebuild one into the view.
    ///
    /// The list leaves archived sessions out, but a full id still opens one,
    /// because the person named it rather than picking it from the list.
    fn resume(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/resume") {
            return None;
        }
        self.remember_workspace();
        self.stash_draft();
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        };
        let summaries = match store.list_active() {
            Ok(summaries) => summaries,
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not list the sessions: {error}"));
                return None;
            }
        };
        let Some(target) = target else {
            self.list_sessions(&summaries);
            return None;
        };
        let chosen = if let Ok(index) = target.parse::<usize>() {
            index
                .checked_sub(1)
                .and_then(|index| summaries.get(index))
                .map(|summary| summary.id.clone())
        } else if let Some(summary) = summaries
            .iter()
            .find(|summary| summary.id.as_str().starts_with(target))
        {
            Some(summary.id.clone())
        } else {
            match store.find(target) {
                Ok(summary) => summary.map(|summary| summary.id),
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            }
        };
        let Some(id) = chosen else {
            self.transcript.push_notice(format!(
                "there is no saved session {target}; /resume lists them"
            ));
            return None;
        };
        match store.load(&id) {
            Ok(messages) => {
                let returning = id.as_str().to_owned();
                let (history, report) = niki_agent::history::restore(store, &id, &messages);
                self.transcript.clear();
                for message in &messages {
                    self.replay(&message.role, &message.content, &message.images);
                }
                let count = messages.len();
                self.transcript.push_notice(format!(
                    "resumed {} ({})",
                    id.as_str(),
                    plural(count, "message")
                ));
                if report.missing_images > 0 {
                    self.transcript.push_notice(format!(
                        "{} attached image(s) are no longer on disk; the model will not see them",
                        report.missing_images
                    ));
                }
                self.session = Some(id);
                self.turn_edits.clear();
                self.undoable.clear();
                self.model_note = None;
                self.checks.clear();
                self.next_check_id = 0;
                self.edit_serial = 0;
                self.pending_check = None;
                self.workspace.check_selected = 0;
                self.workspace.checks_scroll = 0;
                self.workspace.process_selected = 0;
                self.workspace.processes_scroll = 0;
                self.changes = None;
                self.workspace.expanded = None;
                self.workspace.anchor = None;
                self.workspace.inspector = Inspector::Row;
                self.saved_turn = count > 0;
                self.turn_start = None;
                self.scroll.reset();
                self.status.turn = TurnState::Idle;
                self.restore_draft();
                self.warn_unfinished();
                self.restore_workspace(&returning);
                self.resume_notice(&returning);
                Some(Command::LoadHistory(history))
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not resume {target}: {error}"));
                None
            }
        }
    }

    /// `/fork [id]`: copy a saved session — this one by default — and open the
    /// copy, so an experiment never writes over the conversation it came from.
    fn fork_session(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/fork") {
            return None;
        }
        if self.sessions.is_none() {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        }
        let source = match target {
            Some(target) => match self.named_session(target) {
                Ok(Some(id)) => id,
                Ok(None) => {
                    self.transcript.push_notice(format!(
                        "there is no saved session {target}; /resume lists them"
                    ));
                    return None;
                }
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            },
            None => match &self.session {
                Some(id) => id.clone(),
                None => {
                    self.transcript.push_notice(
                        "this session has not been saved yet; /fork <id> copies a saved one",
                    );
                    return None;
                }
            },
        };
        let forked = self
            .sessions
            .as_ref()
            .expect("the store exists")
            .fork(&source);
        match forked {
            Ok(forked) => {
                let command = self.resume(Some(forked.as_str()));
                self.transcript.push_notice(format!(
                    "forked {} from {}",
                    forked.as_str(),
                    source.as_str()
                ));
                command
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not fork {}: {error}", source.as_str()));
                None
            }
        }
    }

    /// `/archive [id]`: hide a saved session from the lists — this one by
    /// default — and, when it was this one, start fresh.
    ///
    /// The archived session stays reachable by id, which is what `niki
    /// sessions archive` does; nothing is deleted.
    fn archive_session(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/archive") {
            return None;
        }
        if self.sessions.is_none() {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        }
        let (id, current) = match target {
            Some(target) => match self.named_session(target) {
                Ok(Some(id)) => {
                    let current = self.session.as_ref() == Some(&id);
                    (id, current)
                }
                Ok(None) => {
                    self.transcript.push_notice(format!(
                        "there is no saved session {target}; /resume lists them"
                    ));
                    return None;
                }
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            },
            None => match &self.session {
                Some(id) => (id.clone(), true),
                None => {
                    self.transcript.push_notice(
                        "this session has not been saved yet; /archive <id> hides a saved one",
                    );
                    return None;
                }
            },
        };
        let archived = self
            .sessions
            .as_ref()
            .expect("the store exists")
            .set_archived(&id, true);
        match archived {
            Ok(()) if current => {
                self.transcript.clear();
                self.pastes.clear();
                self.images.clear();
                self.attach_serial = 0;
                self.scroll.reset();
                self.turn_start = None;
                self.queued.clear();
                self.new_session();
                let next = self
                    .session
                    .as_ref()
                    .map_or_else(|| "a fresh session".to_owned(), |id| id.as_str().to_owned());
                self.transcript.push_notice(format!(
                    "archived {} · started {next}; niki sessions archive --undo restores it",
                    id.as_str()
                ));
                Some(Command::ClearApprovals)
            }
            Ok(()) => {
                self.transcript
                    .push_notice(format!("archived {}", id.as_str()));
                if self.workspace.open {
                    self.workspace.rail = self.rail_entries();
                    self.workspace.rail_selected = self
                        .workspace
                        .rail_selected
                        .min(self.workspace.rail.len().saturating_sub(1));
                }
                None
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not archive {}: {error}", id.as_str()));
                None
            }
        }
    }

    /// The saved session `target` names: its id, a unique id prefix, or a
    /// one-based index into the active list `/resume` prints.
    fn named_session(&self, target: &str) -> Result<Option<SessionId>, String> {
        let Some(store) = &self.sessions else {
            return Ok(None);
        };
        if let Ok(index) = target.parse::<usize>() {
            let summaries = store.list_active().map_err(|error| error.to_string())?;
            return Ok(index
                .checked_sub(1)
                .and_then(|index| summaries.get(index))
                .map(|summary| summary.id.clone()));
        }
        if let Some(summary) = store
            .list_active()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|summary| summary.id.as_str().starts_with(target))
        {
            return Ok(Some(summary.id));
        }
        Ok(store
            .find(target)
            .map_err(|error| error.to_string())?
            .map(|summary| summary.id))
    }

    fn list_sessions(&mut self, summaries: &[Summary]) {
        if summaries.is_empty() {
            self.transcript.push_notice("no sessions are saved yet");
            return;
        }
        self.transcript
            .push_notice("recent sessions; /resume <index> or /resume <id> opens one".to_owned());
        for (index, summary) in summaries.iter().take(RESUME_LIMIT).enumerate() {
            self.transcript.push_notice(format!(
                "{}. {} ({}); {}",
                index + 1,
                summary.id,
                plural(
                    usize::try_from(summary.messages).unwrap_or(usize::MAX),
                    "message"
                ),
                summary.cwd
            ));
        }
        if summaries.len() > RESUME_LIMIT {
            self.transcript.push_notice(format!(
                "and {} more",
                plural(summaries.len() - RESUME_LIMIT, "session")
            ));
        }
    }

    /// `/diff`: the working tree's staged, unstaged and untracked changes.
    ///
    /// Collection runs on its own thread, so the command answers while a turn
    /// is running and a slow repository never blocks the composer. The rows
    /// are appended when the collection arrives: the event loop calls
    /// [`App::poll_diff`] each frame, and a host with no frame loop waits with
    /// [`App::wait_for_diff`].
    fn show_diff(&mut self, argument: Option<&str>) {
        let sections = match argument {
            Some(argument) => match DiffSection::from_argument(argument) {
                Some(section) => vec![section],
                None => {
                    self.transcript.push_notice(format!(
                        "there is no {argument} section; try staged, unstaged, untracked"
                    ));
                    return;
                }
            },
            None => DiffSection::ALL.to_vec(),
        };
        self.collect(change::Request::WorkingTree {
            root: PathBuf::from(&self.status.cwd),
            sections,
            theme: diff_theme(self.palette),
            edits: self.turn_edits.clone(),
        });
    }

    /// Collect the change view one scope shows.
    ///
    /// The workspace inspector calls this for its scope switch and for its
    /// refresh; a classic screen still reports what arrived as a one-line
    /// notice.
    pub fn inspect(&mut self, scope: Scope) {
        let root = PathBuf::from(&self.status.cwd);
        let edits = self.turn_edits.clone();
        let request = match scope {
            Scope::ThisTurn => change::Request::ThisTurn { root, edits },
            Scope::WorkingTree => change::Request::WorkingTree {
                root,
                sections: DiffSection::ALL.to_vec(),
                theme: diff_theme(self.palette),
                edits,
            },
            Scope::AllFiles => change::Request::AllFiles {
                root,
                expand: self.workspace.expanded.clone(),
                theme: diff_theme(self.palette),
                edits,
            },
        };
        self.collect(request);
    }

    /// Start one collection, replacing the one already in flight.
    fn collect(&mut self, request: change::Request) {
        self.diff_generation += 1;
        self.diff_job = Some(change::spawn(self.diff_generation, request));
    }

    /// Whether a collection is in flight.
    #[must_use]
    pub fn diff_pending(&self) -> bool {
        self.diff_job.is_some()
    }

    /// Apply a finished collection without blocking. Returns whether one was
    /// applied, so the event loop knows to redraw.
    pub fn poll_diff(&mut self) -> bool {
        let generation = self.diff_generation;
        let Some(outcome) = self.diff_job.as_ref().and_then(change::Job::try_recv) else {
            return false;
        };
        self.diff_job = None;
        if outcome.generation != generation {
            return false;
        }
        self.apply_collection(outcome)
    }

    /// Wait at most `timeout` for the collection in flight.
    ///
    /// A host with no frame loop uses this; the terminal loop polls instead, so
    /// a key press never waits for git.
    pub fn wait_for_diff(&mut self, timeout: Duration) -> bool {
        let Some(job) = self.diff_job.take() else {
            return false;
        };
        match job.recv_timeout(timeout) {
            Some(outcome) => {
                if outcome.generation != self.diff_generation {
                    return false;
                }
                self.apply_collection(outcome)
            }
            None => {
                self.diff_job = Some(job);
                false
            }
        }
    }

    /// The last collected change view, when there is one.
    #[must_use]
    pub fn changes(&self) -> Option<&ChangeSet> {
        self.changes.as_ref()
    }

    fn apply_collection(&mut self, outcome: change::Outcome) -> bool {
        let summary = describe_changes(&outcome.changes);
        self.changes = Some(outcome.changes);
        if let Some(changes) = self.changes.as_ref() {
            self.workspace.refresh_changes(changes);
        }
        match outcome.views {
            Some(views) => self.push_diff_rows(views),
            None => match outcome.error {
                Some(error) => self.transcript.push_notice(error),
                None => self.transcript.push_notice(summary),
            },
        }
        true
    }

    /// Append the rows `/diff` paints: one per file under its section heading,
    /// then what the cap kept back and the section summary.
    fn push_diff_rows(&mut self, views: Vec<diff_source::SectionView>) {
        if views.iter().all(|view| view.files.is_empty()) {
            self.transcript.push_notice("no changes");
            return;
        }
        for view in views {
            if view.files.is_empty() {
                continue;
            }
            self.transcript.push_notice(view.section.name());
            for file in view.files {
                match file.note {
                    Some(note) => self
                        .transcript
                        .push_notice(format!("{}: {note}", file.path)),
                    None => self.transcript.push_diff(&file.path, file.rendered),
                }
            }
            if let Some(withheld) =
                diff_source::withheld_line(view.withheld_files, view.withheld_lines)
            {
                self.transcript.push_notice(withheld);
            }
            self.transcript.push_notice(diff_source::summary_line(
                view.file_count,
                view.additions,
                view.deletions,
            ));
        }
    }

    /// `/tools`: every registered tool, MCP ones included, one row each.
    /// `/cost`: the tokens the provider has reported for this session.
    ///
    /// Dollars are deliberately absent: a price table would be stale the day a
    /// provider changes it, and a wrong number is worse than none. The token
    /// totals are what every provider reports and what a person can price.
    /// Record one painted frame for `/debug`.
    pub fn record_frame(&mut self, draw: std::time::Duration, events: usize) {
        self.frames.record(draw, events);
    }

    /// `/debug`: the screen's own counters, as the loop measured them.
    ///
    /// Every line is a number the loop produced; nothing is estimated.
    fn show_diagnostics(&mut self) {
        let average = self.frames.average().as_secs_f64() * 1_000.0;
        let p95 = self.frames.percentile(0.95).as_secs_f64() * 1_000.0;
        let last = self.frames.last().as_secs_f64() * 1_000.0;
        let mut lines = format!(
            "diagnostics\n  frame: {average:.2} ms average over {} drawn, {p95:.2} ms p95, {last:.2} ms last\n  events folded into the last frame: {}",
            self.frames.frames(),
            self.frames.events(),
        );
        lines.push_str(&format!(
            "\n  transcript rows: {}",
            self.transcript.rows().len()
        ));
        lines.push_str(&format!("\n  turn: {}", self.status.turn.label()));
        if let Some(report) = self.status.context {
            lines.push_str(&format!(
                "\n  context: {} messages, about {} tokens",
                report.messages,
                format_tokens(report.estimated_tokens as u64),
            ));
            if let Some(window) = self.status.context_window {
                lines.push_str(&format!(" of {}", format_tokens(window as u64)));
            }
        }
        self.transcript.push_notice(lines);
    }

    fn show_cost(&mut self) {
        let Some(usage) = self.status.usage else {
            self.transcript
                .push_notice("no tokens have been reported yet");
            return;
        };
        self.transcript.push_notice(format!(
            "tokens: {} in / {} out / {} total over {} steps",
            format_tokens(usage.input_tokens),
            format_tokens(usage.output_tokens),
            format_tokens(usage.total_tokens()),
            usage.steps
        ));
    }

    /// `/mcp`: every configured server, its transport and its state.
    fn list_mcp(&mut self) {
        if self.mcp.is_empty() {
            self.transcript.push_notice("no MCP servers are configured");
            return;
        }
        for server in &self.mcp {
            let state = match &server.error {
                Some(error) => format!("failed: {error}"),
                None if server.tools == 1 => "1 tool".to_owned(),
                None => format!("{} tools", server.tools),
            };
            self.transcript
                .push_notice(format!("{}  {}  {state}", server.name, server.transport));
        }
    }

    fn list_tools(&mut self) {
        if self.tools.is_empty() {
            self.transcript.push_notice("no tools are registered");
            return;
        }
        for name in &self.tools {
            self.transcript.push_notice(name.clone());
        }
    }

    /// `/version`: the line the person sees, in the product's name.
    fn version(&mut self) {
        self.transcript.push_notice(format!(
            "Niki Agent {} (Rust client)",
            env!("CARGO_PKG_VERSION")
        ));
    }

    /// `/takes`: start takes of a prompt, list them, show or keep one, or
    /// drop them.
    fn takes_command(&mut self, argument: Option<&str>) {
        let argument = argument.map(str::trim).unwrap_or("");
        let mut words = argument.splitn(2, char::is_whitespace);
        let verb = words.next().unwrap_or("");
        let rest = words.next().unwrap_or("").trim();
        let number = || rest.parse::<usize>().ok();
        match verb {
            "" => match &self.takes {
                Some(set) => {
                    for line in set.lines() {
                        self.transcript.push_notice(line);
                    }
                }
                None => self.transcript.push_notice(
                    "usage: /takes [2|3] <prompt> runs the prompt in separate worktrees; \
                     /takes lists them, /takes diff <n>, /takes keep <n>, /takes drop",
                ),
            },
            "drop" => match self.takes.take() {
                Some(mut set) => {
                    set.discard();
                    self.transcript
                        .push_notice("dropped the takes and removed their worktrees");
                }
                None => self.transcript.push_notice("there are no takes to drop"),
            },
            "diff" => {
                let Some(set) = &self.takes else {
                    self.transcript
                        .push_notice("there are no takes; /takes <prompt> starts some");
                    return;
                };
                let Some(number) = number() else {
                    self.transcript.push_notice("usage: /takes diff <n>");
                    return;
                };
                match set.patch(number) {
                    Ok(patch) if patch.trim().is_empty() => self
                        .transcript
                        .push_notice(format!("take {number} changed nothing")),
                    Ok(patch) => {
                        let width = usize::from(self.viewport.0.max(40)).saturating_sub(4);
                        let files =
                            diff_source::file_changes(&patch, width, &diff_theme(self.palette));
                        self.transcript
                            .push_notice(format!("take {number}: {}", plural(files.len(), "file")));
                        for file in files {
                            match file.note {
                                Some(note) => self
                                    .transcript
                                    .push_notice(format!("{}: {note}", file.path)),
                                None => self.transcript.push_diff(&file.path, file.rendered),
                            }
                        }
                    }
                    Err(error) => self.transcript.push_notice(error),
                }
            }
            "keep" => {
                if self.refuse_while_busy("/takes keep") {
                    return;
                }
                let Some(number) = number() else {
                    self.transcript.push_notice("usage: /takes keep <n>");
                    return;
                };
                let Some(set) = self.takes.as_mut() else {
                    self.transcript.push_notice("there are no takes to keep");
                    return;
                };
                let prompt = set.prompt.clone();
                match set.keep(number) {
                    Ok(line) => {
                        self.takes = None;
                        self.edit_serial = self.edit_serial.saturating_add(1);
                        self.changes = None;
                        self.model_note = Some(format!(
                            "[The person applied take {number} of a separate attempt at \"{}\" \
                             to the working tree. Files may differ from what you last read; read \
                             them again before relying on them.]",
                            prompt.replace('"', "'")
                        ));
                        self.transcript.push_notice(line);
                    }
                    Err(error) => self.transcript.push_notice(error),
                }
            }
            _ => {
                let (count, prompt) = match verb.parse::<usize>() {
                    Ok(count) => (count, rest),
                    Err(_) => (2, argument),
                };
                if prompt.is_empty() {
                    self.transcript.push_notice("usage: /takes [2|3] <prompt>");
                    return;
                }
                if !(2..=crate::takes::MAX_TAKES).contains(&count) {
                    self.transcript
                        .push_notice(format!("takes run 2 or 3 attempts, not {count}"));
                    return;
                }
                if self.takes_running() {
                    self.transcript.push_notice(
                        "takes are still running; /takes drop stops them before starting more",
                    );
                    return;
                }
                let Some(runner) = self.take_runner.clone() else {
                    self.transcript
                        .push_notice("takes are not available in this build");
                    return;
                };
                // Older takes go first, so their worktrees never outlive the
                // set that replaces them.
                if let Some(mut old) = self.takes.take() {
                    old.discard();
                }
                let mode = match self.status.mode {
                    Mode::Manual => "auto",
                    other => other.label(),
                };
                let system = self.refresh_system.as_ref().map(|compose| compose());
                match crate::takes::TakeSet::start(
                    &runner,
                    Path::new(&self.status.cwd),
                    prompt,
                    &self.status.model,
                    mode,
                    system.as_deref(),
                    count,
                ) {
                    Ok(set) => {
                        self.transcript.push_notice(format!(
                            "started {count} takes in separate worktrees with {} in {mode} mode; \
                             each runs the prompt once, so this costs about {count}× the tokens. \
                             Your working tree is not touched until /takes keep <n>",
                            self.status.model
                        ));
                        self.takes = Some(set);
                    }
                    Err(error) => self.transcript.push_notice(error),
                }
            }
        }
    }

    /// Put back every file the newest editing turn changed.
    ///
    /// A file is restored only while it still holds exactly what that turn
    /// left; a file someone changed since is reported and left alone, so an
    /// undo never overwrites later work. A file the turn created is removed.
    /// The next prompt tells the model which files went back.
    fn undo(&mut self) {
        if self.undoable.is_empty() {
            self.transcript
                .push_notice("nothing to undo: no turn in this session changed a file");
            return;
        }
        let records = std::mem::take(&mut self.undoable);
        let mut paths: Vec<&PathBuf> = Vec::new();
        for record in &records {
            if !paths.contains(&&record.path) {
                paths.push(&record.path);
            }
        }
        let root = PathBuf::from(&self.status.cwd);
        let shown = |path: &Path| {
            path.strip_prefix(&root)
                .unwrap_or(path)
                .display()
                .to_string()
        };
        let mut restored = Vec::new();
        let mut skipped = Vec::new();
        for path in paths {
            let mut writes = records.iter().filter(|record| &record.path == path);
            // INFALLIBLE: `path` was taken from these records.
            let Some(first) = writes.next() else {
                continue;
            };
            let last = writes.next_back().unwrap_or(first);
            let current = match std::fs::read(path) {
                Ok(bytes) => Some(bytes),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    skipped.push(format!("{} ({error})", shown(path)));
                    continue;
                }
            };
            if !last.holds(current.as_deref()) {
                skipped.push(format!("{} (changed after the turn wrote it)", shown(path)));
                continue;
            }
            let outcome = match (&first.before_sha, &first.before_text) {
                (None, _) => match std::fs::remove_file(path) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                    _ => Ok("removed"),
                },
                (Some(_), Some(text)) => std::fs::write(path, text).map(|()| "restored"),
                (Some(_), None) => {
                    skipped.push(format!(
                        "{} (its earlier content was not kept: binary or over 256 KiB)",
                        shown(path)
                    ));
                    continue;
                }
            };
            match outcome {
                Ok(word) => restored.push(format!("{} {word}", shown(path))),
                Err(error) => skipped.push(format!("{} ({error})", shown(path))),
            }
        }
        if !restored.is_empty() {
            self.edit_serial = self.edit_serial.saturating_add(1);
            self.changes = None;
            self.model_note = Some(format!(
                "[The person undid your file changes from an earlier turn: {}. Those files are \
                 back to how they were before that turn; read them again before relying on \
                 their contents.]",
                restored.join(", ")
            ));
        }
        let mut line = if restored.is_empty() {
            "undo put nothing back".to_owned()
        } else {
            format!("undo: {}", restored.join(", "))
        };
        if !skipped.is_empty() {
            line.push_str(&format!("; left alone: {}", skipped.join(", ")));
        }
        if !restored.is_empty() {
            line.push_str("; the next prompt tells the model");
        }
        self.transcript.push_notice(line);
    }

    /// Create the session row a fresh view writes into.
    ///
    /// A new session also forgets the approvals granted "for this session": the
    /// rules live only in memory and must not outlive the session they were
    /// given in. The configured shell allow-list is untouched.
    fn new_session(&mut self) {
        self.remember_workspace();
        self.stash_draft();
        self.session = None;
        self.turn_edits.clear();
        self.undoable.clear();
        self.model_note = None;
        self.checks.clear();
        self.next_check_id = 0;
        self.edit_serial = 0;
        self.pending_check = None;
        self.workspace.check_selected = 0;
        self.workspace.checks_scroll = 0;
        self.workspace.process_selected = 0;
        self.workspace.processes_scroll = 0;
        self.changes = None;
        self.workspace.expanded = None;
        self.workspace.anchor = None;
        self.workspace.inspector = Inspector::Row;
        self.saved_turn = false;
        self.session_allow = ProgramAllow::default();
        self.preview_capture = None;
        self.preview_screenshot = None;
        self.previous_screenshot = None;
        self.shot_serial = 0;
        let created = self
            .sessions
            .as_ref()
            .map(|store| store.create(&self.status.cwd));
        match created {
            Some(Ok(id)) => self.session = Some(id),
            Some(Err(error)) => self
                .transcript
                .push_notice(format!("warning: this session will not be saved: {error}")),
            None => {}
        }
        self.restore_draft();
        if self.workspace.open {
            self.workspace.rail = self.rail_entries();
            self.workspace.rail_selected = 0;
        }
    }

    /// Print the background processes the turns started, one row each.
    fn list_processes(&mut self) -> Option<Command> {
        let Some(processes) = self.processes.clone() else {
            self.transcript.push_notice("no background processes");
            return None;
        };
        let listed = processes.list();
        if listed.is_empty() {
            self.transcript.push_notice(
                "no background processes; a turn starts one with `background: true` on the shell tool",
            );
            return None;
        }
        for info in listed {
            self.transcript.push_notice(format!(
                "process {} · {} · {} · {}",
                info.id,
                info.state.label(),
                format_elapsed(info.elapsed),
                info.command
            ));
        }
        None
    }

    /// Ask one background process to end, by the id `/ps` printed.
    fn stop_process(&mut self, argument: Option<&str>) -> Option<Command> {
        let Some(processes) = self.processes.clone() else {
            self.transcript.push_notice("no background processes");
            return None;
        };
        let Some(argument) = argument else {
            self.transcript
                .push_notice("usage: /stop <id>; /ps lists the ids");
            return None;
        };
        let Ok(id) = argument.parse::<u64>() else {
            self.transcript.push_notice(format!(
                "`{argument}` is not a process id; /ps lists the ids"
            ));
            return None;
        };
        match processes.stop(id) {
            StopOutcome::Signalled => self
                .transcript
                .push_notice(format!("stop requested for process {id}")),
            StopOutcome::AlreadyFinished => self
                .transcript
                .push_notice(format!("process {id} had already finished")),
            StopOutcome::Unknown => self
                .transcript
                .push_notice(format!("no background process {id}")),
        }
        None
    }

    /// Refuse a command that would pull rows out from under a running turn.
    fn refuse_while_busy(&mut self, command: &str) -> bool {
        if !self.status.turn.is_busy() {
            return false;
        }
        self.transcript.push_notice(format!(
            "{command} waits until the turn finishes; press ctrl+c to stop it"
        ));
        true
    }

    /// Append the rows of the turn that just finished to the session store.
    ///
    /// Only the rows of this turn are written, and a failed or cancelled turn
    /// is kept as far as it got (RULES.md 6).
    fn persist_turn(&mut self) {
        let Some(start) = self.turn_start.take() else {
            return;
        };
        let (Some(store), Some(session)) = (&self.sessions, &self.session) else {
            return;
        };
        let mut failure = None;
        let mut saved = false;
        let images = std::mem::take(&mut self.turn_images);
        let mut attached = false;
        {
            let rows = self.transcript.rows();
            for row in rows.iter().skip(start) {
                let Some((role, content)) = persisted(row) else {
                    continue;
                };
                // The prompt row carries the images; every other row of the
                // turn is text.
                let payload: &[Image] = if role == "user" && !attached {
                    attached = true;
                    &images
                } else {
                    &[]
                };
                match store.append_with_images(session, role, &content, payload) {
                    Ok(_) => saved = true,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
        }
        if saved {
            self.saved_turn = true;
        }
        if let Some(error) = failure {
            self.transcript
                .push_notice(format!("warning: the session was not saved: {error}"));
        }
    }

    /// Rebuild one stored message into the view.
    ///
    /// A prompt whose images were stored says so when their files have since
    /// gone: the chip stays in the text, but the bytes cannot be shown again and
    /// the row should not pretend otherwise.
    fn replay(&mut self, role: &str, content: &str, images: &[SavedImage]) {
        match role {
            "user" => {
                self.transcript.push_user(content);
                let missing = self.missing_media(images);
                if missing > 0 {
                    self.transcript.push_notice(format!(
                        "{missing} attached image{} no longer on disk; reopen the prompt from its file",
                        if missing == 1 { " is" } else { "s are" }
                    ));
                }
            }
            "assistant" => {
                self.transcript.push_assistant(content);
                self.transcript.end_stream();
            }
            "tool_call" => {
                let (name, arguments) = split_record(content);
                self.transcript.push_tool_call(name, arguments);
            }
            "tool_result" => {
                let (name, output) = split_record(content);
                self.transcript.push_tool_result(name, output, false);
            }
            "tool_error" => {
                let (name, output) = split_record(content);
                self.transcript.push_tool_result(name, output, true);
            }
            "error" => self.transcript.push_error(content),
            other => self.transcript.push_notice(format!("{other}: {content}")),
        }
    }

    /// How many of a row's images are no longer readable from the media store.
    fn missing_media(&self, images: &[SavedImage]) -> usize {
        if images.is_empty() {
            return 0;
        }
        let Some(dir) = self.sessions.as_ref().and_then(SessionStore::media_dir) else {
            return 0;
        };
        images
            .iter()
            .filter(|image| SessionStore::image(&dir, image).is_none())
            .count()
    }
}

/// How one transcript row is written to the store, if it is written at all.
///
/// Roles are `user`, `assistant`, `tool_call`, `tool_result`, `tool_error` and
/// `error`; a tool row's first line is its name and the rest is its arguments or
/// output, so a resumed transcript shows the same rows. Notices, diffs and the
/// closing line of a turn are view furniture and stay out of the store: a
/// resumed session must not show a second summary for a turn already read.
fn persisted(row: &Row) -> Option<(&'static str, String)> {
    let record = match row.kind {
        RowKind::User => ("user", row.text.clone()),
        RowKind::Assistant => ("assistant", row.text.clone()),
        RowKind::ToolCall => ("tool_call", titled(row)),
        RowKind::ToolResult => ("tool_result", titled(row)),
        RowKind::Error if row.title.is_some() => ("tool_error", titled(row)),
        RowKind::Error => ("error", row.text.clone()),
        RowKind::Notice | RowKind::Diff | RowKind::Summary | RowKind::SummaryFailed => return None,
    };
    Some(record)
}

fn titled(row: &Row) -> String {
    match &row.title {
        Some(title) => format!("{title}\n{}", row.text),
        None => row.text.clone(),
    }
}

fn split_record(content: &str) -> (&str, &str) {
    content.split_once('\n').unwrap_or((content, ""))
}

/// One session browser row from a store summary.
fn thread_entry(summary: &Summary) -> ThreadEntry {
    ThreadEntry::new(
        summary.id.as_str(),
        summary.title.as_deref().or(summary.first_prompt.as_deref()),
        summary.messages,
        summary.cwd.as_str(),
    )
}

/// The argument string a shell call shows in its transcript row.
fn shell_arguments(command: &str) -> String {
    serde_json::json!({ "command": command }).to_string()
}

/// The chip that stands in for a long paste in the composer.
fn paste_chip(number: usize, text: &str) -> String {
    let lines = text.lines().count().max(1);
    format!("[pasted #{number}, {}]", plural(lines, "line"))
}

/// The chip that stands in for an attached image in the composer.
fn image_chip(number: usize, name: &str) -> String {
    format!("[image #{number}: {name}]")
}

/// Every line of a paste as an image, when every line names one.
///
/// A single path with spaces, a quoted path, a `file://` URL and a stack of
/// dropped files all pass; anything that is not an image file fails whole, so a
/// paste of ordinary text is never half-attached.
fn image_paths(text: &str) -> Option<Vec<Image>> {
    let mut images = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            return None;
        }
        images.push(attach::from_path(Path::new(line)).ok()?);
    }
    (!images.is_empty()).then_some(images)
}

/// A byte count in the unit a person reads it in.
fn human_bytes(bytes: usize) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    let amount = bytes as f64;
    if amount >= MB {
        format!("{:.1} MB", amount / MB)
    } else if amount >= KB {
        format!("{:.0} kB", amount / KB)
    } else {
        format!("{bytes} B")
    }
}

fn describe_changes(changes: &ChangeSet) -> String {
    if changes.entries.is_empty() {
        return format!("no changes in the {}", changes.scope.label());
    }
    let files = changes.entries.len();
    if changes.scope == Scope::AllFiles {
        return format!("{}: {}", changes.scope.label(), plural(files, "file"));
    }
    let hunks = changes.hunk_count();
    format!(
        "{}: {} and {}",
        changes.scope.label(),
        plural(files, "file"),
        plural(hunks, "hunk")
    )
}

/// The draft text `/preview attach` inserts: what the capture found, in a
/// bounded form. Page text is untrusted data and is deliberately not copied;
/// the names and the route are what a correction can point at.
fn preview_outline(capture: &niki_preview::Capture) -> String {
    let mut text = format!("Page {} — {}\n", capture.title, capture.url);
    if !capture.headings.is_empty() {
        text.push_str("Headings: ");
        text.push_str(&capture.headings.join("; "));
        text.push('\n');
    }
    for control in capture.controls.iter().take(20) {
        text.push_str(&format!("- {} {:?}\n", control.role, control.name));
    }
    if !capture.console_errors.is_empty() {
        text.push_str(&format!(
            "Console errors: {}\n",
            capture.console_errors.len()
        ));
    }
    text
}

/// Split `/preview shot` arguments into a URL and an optional selector.
fn split_shot(rest: &str) -> (&str, Option<&str>) {
    match rest.split_once(" --selector ") {
        Some((url, selector)) => {
            let selector = selector.trim();
            (url.trim(), (!selector.is_empty()).then_some(selector))
        }
        None => (rest.trim(), None),
    }
}

fn describe_preview_area(area: &niki_preview::Area) -> String {
    match area {
        niki_preview::Area::Viewport => "viewport".to_owned(),
        niki_preview::Area::Region {
            x,
            y,
            width,
            height,
        } => format!("region {x},{y} {width}x{height}"),
        niki_preview::Area::Selector { selector } => format!("selector {selector:?}"),
    }
}

fn plural(count: usize, noun: &str) -> String {
    if count == 1 {
        format!("{count} {noun}")
    } else {
        format!("{count} {noun}s")
    }
}

fn add_usage(total: &mut Usage, usage: Usage) {
    total.input_tokens += usage.input_tokens;
    total.output_tokens += usage.output_tokens;
}

fn is_cancelled(stop: &StopReason) -> bool {
    matches!(stop, StopReason::Other(reason) if reason == "cancelled")
}

/// The file a successful `write_file` or `edit_file` call will have changed.
fn written_path(name: &str, arguments: &str) -> Option<String> {
    if name != "write_file" && name != "edit_file" {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(arguments).ok()?;
    ["file_path", "path"]
        .iter()
        .find_map(|key| value.get(key).and_then(|path| path.as_str()))
        .map(str::to_owned)
}

/// A name for a custom provider that no table already uses.
fn unique_connect_name(config: &Config) -> String {
    if !config.providers.contains_key("custom") {
        return "custom".to_owned();
    }
    for suffix in 2..1000 {
        let candidate = format!("custom{suffix}");
        if !config.providers.contains_key(&candidate) {
            return candidate;
        }
    }
    "custom".to_owned()
}

fn clipboard_disabled() -> bool {
    matches!(std::env::var("NIKI_NO_CLIPBOARD").as_deref(), Ok("1"))
}

/// The diff colours the current palette paints with.
fn diff_theme(palette: &Palette) -> DiffTheme {
    let rgb = |color: niki_tui_themes::Rgb| niki_render::Rgb::new(color.r, color.g, color.b);
    DiffTheme::new(
        rgb(palette.ok),
        rgb(palette.error),
        rgb(palette.accent),
        rgb(palette.muted),
    )
}

/// Whether two roots name the same directory.
///
/// The worker is started once with one root, so a session under a different
/// root cannot be resumed in this process; the rail says so instead of
/// pretending it switched.
/// A shelf name from the draft's first line, short enough for one row.
fn draft_name(text: &str) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("untitled draft");
    let mut name: String = line.chars().take(40).collect();
    if line.chars().count() > 40 {
        name.push('…');
    }
    name
}

/// What an action is called when it is offered beside the evidence it acts on.
///
/// The key stays the action's `[keys]` name so ordinary vocabulary finds it;
/// only the label carries the context, because "attach evidence" says less than
/// "put this row in the draft" when the row is already under the cursor.
fn context_label(inspector: Inspector, action: Action) -> &'static str {
    match (inspector, action) {
        (Inspector::Row, Action::AttachEvidence) => "put this row in the draft",
        (Inspector::Changes, Action::AttachEvidence) => "ask about these lines",
        (Inspector::Checks, Action::AttachEvidence) => "use this output in prompt",
        (Inspector::Row, Action::Pin) => "pin this row",
        (Inspector::Changes, Action::Pin) => "pin this hunk",
        (Inspector::Row, Action::Back) => "back to the conversation",
        (Inspector::Checks, Action::Back) | (Inspector::Processes, Action::Back) => {
            "back to the conversation"
        }
        _ => action.as_str(),
    }
}

fn same_root(left: &str, right: &str) -> bool {
    let canon = |path: &str| {
        Path::new(path)
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from(path))
    };
    canon(left) == canon(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change::{ChangeEntry, ChangeHunk, Owner};
    use niki_tools::{AskOption, AskRequest};
    use niki_tui::Keymap;
    use std::collections::BTreeMap;

    fn change_hunk(new_start: u32, text: &str) -> niki_render::Hunk {
        niki_render::Hunk {
            old_start: new_start,
            new_start,
            lines: vec![niki_render::DiffLine {
                kind: niki_render::DiffKind::Add,
                old_no: None,
                new_no: Some(new_start),
                text: text.to_owned(),
            }],
        }
    }

    fn change_view(files: &[(&str, Vec<niki_render::Hunk>)]) -> ChangeSet {
        ChangeSet {
            scope: Scope::ThisTurn,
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
                    additions: 1,
                    deletions: 0,
                })
                .collect(),
            withheld: None,
        }
    }

    fn collected(app: &mut App, changes: ChangeSet) {
        app.apply_collection(change::Outcome {
            generation: 0,
            views: None,
            changes,
            error: None,
        });
    }

    fn app() -> App {
        App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: PathBuf::from("/work"),
        })
    }

    #[test]
    fn park_keeps_the_composer_and_recall_restores_it() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(&mut app, "keep this\nand this");
        app.slash("/park shorter error");

        let drafts = app
            .sessions
            .as_ref()
            .expect("store")
            .drafts(&root)
            .expect("drafts");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].name, "shorter error");
        assert_eq!(drafts[0].text, "keep this\nand this");
        assert_eq!(drafts[0].cursor, 18, "the caret is where it was parked");

        app.composer.clear();
        app.slash("/drafts");
        assert!(matches!(app.modal, Some(Modal::Drafts(_))));
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.text(), "keep this\nand this");
        assert_eq!(app.composer.cursor(), 18);
        assert!(app.modal.is_none());
    }

    #[test]
    fn a_recipe_saves_the_draft_and_the_last_check() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        app.checks.push(CheckRecord::from_error(
            1,
            "call-1".to_owned(),
            "cargo test --workspace".to_owned(),
            root.clone(),
            "boom",
            0,
        ));
        let draft = "shorten this failure\nfor a first-time contributor";
        type_text(&mut app, draft);

        app.slash("/recipe save shorter error");

        assert_eq!(app.composer.text(), draft, "saving keeps the draft");
        let saved = app
            .sessions
            .as_ref()
            .expect("store")
            .recipe(&root, "shorter error")
            .expect("read")
            .expect("a saved exercise");
        assert_eq!(saved.instruction, draft);
        assert_eq!(saved.command.as_deref(), Some("cargo test --workspace"));
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("saved `shorter error`"), "{}", last.text);
        assert!(
            last.text.contains("cargo test --workspace"),
            "{}",
            last.text
        );
    }

    #[test]
    fn bare_recipe_saves_the_draft_under_its_first_line() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(
            &mut app,
            "lead with the recovery command\nand keep the exit code",
        );

        app.slash("/recipe");

        assert_eq!(
            app.composer.text(),
            "lead with the recovery command\nand keep the exit code",
            "the palette path keeps the draft"
        );
        let saved = app
            .sessions
            .as_ref()
            .expect("store")
            .recipe(&root, "lead with the recovery command")
            .expect("read")
            .expect("a saved exercise");
        assert_eq!(
            saved.instruction,
            "lead with the recovery command\nand keep the exit code"
        );
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("saved `lead with the recovery command`"),
            "{}",
            last.text
        );
    }

    #[test]
    fn a_save_without_a_check_says_there_is_no_verification_command() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(&mut app, "explain the failing step first");

        app.slash("/recipe save order-the-error");

        let saved = app
            .sessions
            .as_ref()
            .expect("store")
            .recipe(&root, "order-the-error")
            .expect("read")
            .expect("a saved exercise");
        assert!(saved.command.is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("no verification command"),
            "{}",
            last.text
        );
    }

    #[test]
    fn recalling_a_recipe_fills_an_empty_composer_and_refuses_to_replace_a_draft() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        app.checks.push(CheckRecord::from_error(
            1,
            "call-1".to_owned(),
            "cargo test --workspace".to_owned(),
            root.clone(),
            "boom",
            0,
        ));
        type_text(&mut app, "shorten this failure");
        app.slash("/recipe save shorter error");
        app.composer.clear();

        app.slash("/recipe shorter error");

        assert_eq!(app.composer.text(), "shorten this failure");
        let rows = app.transcript.rows();
        let tail: Vec<&str> = rows
            .iter()
            .rev()
            .take(2)
            .map(|row| row.text.as_str())
            .collect();
        assert!(
            tail.iter()
                .any(|text| text.contains("cargo test --workspace")
                    && text.contains("nothing runs until you send it")),
            "{tail:?}"
        );

        app.composer.clear();
        type_text(&mut app, "keep me");
        app.slash("/recipe shorter error");
        assert_eq!(app.composer.text(), "keep me", "the draft is not replaced");
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("park or clear it"), "{}", last.text);
    }

    #[test]
    fn recipes_list_for_their_workspace_survive_a_restart_and_delete() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(&mut app, "shorten this failure");
        app.slash("/recipe save shorter error");
        app.composer.clear();

        app.slash("/recipe");
        let rows = app.transcript.rows();
        let listed: Vec<&str> = rows
            .iter()
            .rev()
            .take(3)
            .map(|row| row.text.as_str())
            .collect();
        assert!(
            listed.iter().any(|text| text.contains("shorter error")),
            "{listed:?}"
        );

        let mut next = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        next.attach_sessions(store(&temp));
        next.slash("/recipe");
        assert!(
            next.transcript
                .rows()
                .iter()
                .any(|row| row.text.contains("shorter error")),
            "a restart still lists the saved exercise"
        );

        let other = temp.path().join("elsewhere");
        std::fs::create_dir_all(&other).expect("dir");
        assert!(
            app.sessions
                .as_ref()
                .expect("store")
                .recipes(&other)
                .expect("recipes")
                .is_empty(),
            "another workspace sees none of them"
        );

        app.slash("/recipe delete shorter error");
        assert!(
            app.sessions
                .as_ref()
                .expect("store")
                .recipes(&root)
                .expect("recipes")
                .is_empty()
        );
        app.slash("/recipe delete shorter error");
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("no exercise named"), "{}", last.text);
    }

    #[test]
    fn parking_the_same_name_replaces_the_old_row_and_d_removes_it() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(&mut app, "one");
        app.slash("/park idea");
        app.composer.clear();
        type_text(&mut app, "two");
        app.slash("/park idea");
        let drafts = app
            .sessions
            .as_ref()
            .expect("store")
            .drafts(&root)
            .expect("drafts");
        assert_eq!(drafts.len(), 1, "the name is the key");
        assert_eq!(drafts[0].text, "two");

        app.slash("/drafts");
        press(&mut app, KeyCode::Delete);
        assert!(
            app.sessions
                .as_ref()
                .expect("store")
                .drafts(&root)
                .expect("drafts")
                .is_empty()
        );
    }

    #[test]
    fn ctrl_r_in_the_shelf_renames_the_parked_draft() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        type_text(&mut app, "one");
        app.slash("/park idea");
        app.slash("/drafts");
        press_ctrl(&mut app, 'r');
        for _ in 0.."idea".len() {
            press(&mut app, KeyCode::Backspace);
        }
        type_text(&mut app, "short");
        press(&mut app, KeyCode::Enter);
        let drafts = app
            .sessions
            .as_ref()
            .expect("store")
            .drafts(&root)
            .expect("drafts");
        assert_eq!(drafts.len(), 1);
        assert_eq!(drafts[0].name, "short");
        assert_eq!(drafts[0].text, "one");
    }

    #[test]
    fn parking_an_empty_composer_writes_nothing() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        app.slash("/park nothing");
        assert!(
            app.sessions
                .as_ref()
                .expect("store")
                .drafts(&root)
                .expect("drafts")
                .is_empty()
        );
    }

    #[test]
    fn review_previews_then_writes_without_overwriting_or_leaking_a_secret() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        collected(
            &mut app,
            change_view(&[(
                "src/app.rs",
                vec![change_hunk(3, "token=ghp_abcdefghijklmnopqrst")],
            )]),
        );
        app.pending = Some(ApprovalRequest::command("cargo test", Mode::Manual));

        app.slash("/review");
        let preview = app
            .transcript
            .rows()
            .last()
            .map(|row| row.text.clone())
            .expect("a notice");
        assert!(preview.contains("## Selected change"), "{preview}");
        assert!(!preview.contains("ghp_abcdefghijklmnopqrst"), "{preview}");
        assert!(!root.join("niki-review").exists(), "preview wrote a file");

        app.slash("/review review.md");
        let written = root.join("review.md");
        let text = std::fs::read_to_string(&written).expect("written summary");
        assert!(text.contains("approval pending: `cargo test`"), "{text}");
        assert!(text.contains("src/app.rs"), "{text}");
        assert!(!text.contains("ghp_abcdefghijklmnopqrst"), "{text}");
        assert!(text.contains("## Checks"), "{text}");

        app.slash("/review review.md");
        assert!(
            root.join("review-2.md").exists(),
            "a second write must not replace the first"
        );
    }

    fn store(temp: &tempfile::TempDir) -> SessionStore {
        SessionStore::open(temp.path().join("sessions.db")).expect("session store")
    }

    fn outcome() -> RunOutcome {
        RunOutcome {
            text: String::new(),
            steps: 1,
            tool_calls: 0,
            stop: StopReason::EndTurn,
            usage: Usage::default(),
        }
    }

    fn press(app: &mut App, code: KeyCode) -> Option<Command> {
        app.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn press_ctrl(app: &mut App, character: char) -> Option<Command> {
        app.handle_key(KeyEvent::new(
            KeyCode::Char(character),
            KeyModifiers::CONTROL,
        ))
    }

    fn stroke(app: &mut App, code: KeyCode) {
        let _ = press(app, code);
    }

    fn type_text(app: &mut App, text: &str) {
        for character in text.chars() {
            stroke(app, KeyCode::Char(character));
        }
    }

    #[test]
    fn ps_lists_background_work_and_stop_explains_a_missing_id() {
        let mut app = app();
        app.set_processes(Arc::new(Processes::new()));

        type_text(&mut app, "/ps");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("no background processes"),
            "{}",
            last.text
        );

        type_text(&mut app, "/stop");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("usage: /stop <id>"), "{}", last.text);

        type_text(&mut app, "/stop 7");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("no background process 7"),
            "{}",
            last.text
        );

        type_text(&mut app, "/stop x");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("is not a process id"), "{}", last.text);
    }

    #[test]
    fn ps_without_a_registry_says_there_is_nothing_to_list() {
        let mut app = app();
        type_text(&mut app, "/ps");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("no background processes"),
            "{}",
            last.text
        );
    }

    #[test]
    fn context_doctor_splits_the_next_request() {
        let mut app = app();
        app.show_audit(niki_agent::ContextAudit {
            system_tokens: 800,
            tool_schema_tokens: 1200,
            message_tokens: 200,
            tool_count: 12,
        });
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(
            last.text,
            "context: 800 system + 1,200 tool schemas + 200 messages = 2,200 tokens across 12 tools"
        );
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    #[test]
    fn context_doctor_asks_the_worker() {
        let mut app = app();
        type_text(&mut app, "/context-doctor");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Command::Audit));
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn cost_reports_the_tokens_the_provider_counted() {
        let mut app = app();
        app.set_context(
            ContextReport::default(),
            SessionUsage {
                input_tokens: 1200,
                output_tokens: 345,
                steps: 3,
            },
        );
        type_text(&mut app, "/cost");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(
            last.text,
            "tokens: 1,200 in / 345 out / 1,545 total over 3 steps"
        );
    }

    #[test]
    fn cost_before_any_turn_says_nothing_has_been_counted() {
        let mut app = app();
        type_text(&mut app, "/cost");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.text, "no tokens have been reported yet");
    }

    #[test]
    fn copy_and_editor_are_the_commands_behind_the_chords() {
        let mut app = app();
        type_text(&mut app, "/editor");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Command::EditPrompt));
        type_text(&mut app, "/copy");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.text, "no answer to copy yet");
    }

    #[test]
    fn mcp_lists_each_server_with_its_transport_and_state() {
        let mut app = app();
        app.set_mcp(vec![
            McpServerInfo {
                name: "files".to_owned(),
                transport: "stdio mcp-files".to_owned(),
                tools: 3,
                error: None,
            },
            McpServerInfo {
                name: "remote".to_owned(),
                transport: "http https://example.test/mcp".to_owned(),
                tools: 0,
                error: Some("connect timed out".to_owned()),
            },
        ]);
        type_text(&mut app, "/mcp");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        let texts: Vec<&str> = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect();
        assert_eq!(texts[0], "files  stdio mcp-files  3 tools");
        assert_eq!(
            texts[1],
            "remote  http https://example.test/mcp  failed: connect timed out"
        );
    }

    #[test]
    fn mcp_without_servers_says_so() {
        let mut app = app();
        type_text(&mut app, "/mcp");
        assert!(press(&mut app, KeyCode::Enter).is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.text, "no MCP servers are configured");
    }

    #[test]
    fn typing_and_enter_sends_a_prompt() {
        let mut app = app();
        type_text(&mut app, "list the files");
        assert_eq!(app.composer.text(), "list the files");
        assert_eq!(app.status.turn, TurnState::Idle);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("list the files".to_owned()))
        );
        assert!(app.composer.is_empty());
        assert_eq!(app.transcript.rows().len(), 1);
        assert_eq!(app.transcript.rows()[0].kind, RowKind::User);
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn an_empty_enter_sends_nothing() {
        let mut app = app();
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        type_text(&mut app, "   ");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(app.transcript.is_empty());
    }

    #[test]
    fn control_g_hands_the_draft_to_the_editor_without_starting_a_turn() {
        let mut app = app();
        let edit = KeyEvent::new(KeyCode::Char('g'), KeyModifiers::CONTROL);
        assert_eq!(
            app.handle_key(edit),
            Some(Command::EditPrompt),
            "an empty composer can still be edited"
        );
        assert_eq!(app.status.turn, TurnState::Idle);
        assert!(app.transcript.is_empty(), "no turn is recorded");

        type_text(&mut app, "half a thought");
        assert_eq!(app.handle_key(edit), Some(Command::EditPrompt));
        assert_eq!(app.composer.text(), "half a thought");
        assert_eq!(app.status.turn, TurnState::Idle);
        assert!(app.transcript.is_empty(), "ctrl+g never starts a turn");
    }

    #[test]
    fn a_finished_edit_replaces_the_draft_and_leaves_the_cursor_at_the_end() {
        let mut app = app();
        type_text(&mut app, "replace me");
        app.finish_edit(Ok("a longer\nreplacement".to_owned()));
        assert_eq!(app.composer.text(), "a longer\nreplacement");
        assert_eq!(app.composer.row_col(), (1, 11));
        assert!(app.transcript.is_empty());
    }

    #[test]
    fn a_failed_edit_keeps_the_draft_and_says_why() {
        let mut app = app();
        type_text(&mut app, "half a thought");
        app.finish_edit(Err("editor exited with status 3".to_owned()));
        assert_eq!(app.composer.text(), "half a thought");
        let last = app.transcript.rows().last().expect("a warning");
        assert_eq!(last.kind, RowKind::Notice);
        assert_eq!(last.text, "editor exited with status 3");
    }

    #[test]
    fn alt_enter_starts_a_second_line_instead_of_sending() {
        let mut app = app();
        type_text(&mut app, "first");
        let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(app.handle_key(key), None);
        type_text(&mut app, "second");
        assert_eq!(app.composer.line_count(), 2);
        assert_eq!(app.composer_height(), 3);
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Command::Submit("first\nsecond".to_owned()))
        );
    }

    #[test]
    fn escape_clears_the_draft_before_it_stops_a_turn() {
        let mut app = app();
        type_text(&mut app, "half a thought");
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(app.composer.is_empty());

        app.status.turn = TurnState::Working;
        assert_eq!(press(&mut app, KeyCode::Esc), Some(Command::Cancel));
        app.status.turn = TurnState::Idle;
        assert_eq!(press(&mut app, KeyCode::Esc), None);
    }

    #[test]
    fn a_remapped_chord_runs_its_action() {
        let mut app = app();
        app.set_keymap(
            Keymap::with_overrides(&BTreeMap::from([("f2".to_owned(), "new".to_owned())]))
                .expect("override"),
        );
        app.transcript.push_user("before".to_owned());
        stroke(&mut app, KeyCode::F(2));
        let screen = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            !screen.contains("before"),
            "the old view was cleared: {screen}"
        );
        assert!(screen.contains("started a fresh session"), "{screen}");
    }

    #[test]
    fn a_modal_keeps_the_keys_a_remap_would_take() {
        let mut app = app();
        app.open_help();
        app.set_keymap(
            Keymap::with_overrides(&BTreeMap::from([("f2".to_owned(), "quit".to_owned())]))
                .expect("override"),
        );
        assert_eq!(press(&mut app, KeyCode::F(2)), None);
        assert!(app.modal.is_some(), "the help modal still owns the screen");
    }

    #[test]
    fn the_composer_still_gets_characters_and_tab() {
        let mut app = app();
        type_text(&mut app, "ab");
        assert_eq!(app.composer.text(), "ab");
        assert_eq!(press(&mut app, KeyCode::Tab), None);
    }

    fn seeded(prompts: &[&str]) -> App {
        let mut app = app();
        let mut history = History::default();
        for prompt in prompts {
            let _ = history.record(prompt);
        }
        app.attach_history(history);
        app
    }

    #[test]
    fn tab_takes_the_rest_of_a_remembered_prompt() {
        let mut app = seeded(&["run the workspace tests twice"]);
        type_text(&mut app, "run the work");
        assert_eq!(
            app.inline_suggestion().as_deref(),
            Some("space tests twice")
        );
        stroke(&mut app, KeyCode::Tab);
        assert_eq!(app.composer.text(), "run the workspace tests twice");
    }

    #[test]
    fn enter_sends_what_was_typed_not_the_suggestion() {
        let mut app = seeded(&["run the workspace tests twice"]);
        type_text(&mut app, "run the work");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("run the work".to_owned()))
        );
    }

    #[test]
    fn the_command_list_keeps_tab_for_itself() {
        let mut app = seeded(&["/help the tests"]);
        type_text(&mut app, "/he");
        assert!(app.completion().is_some(), "the list is open");
        assert_eq!(app.inline_suggestion(), None);
    }

    #[test]
    fn a_cursor_before_the_end_suggests_nothing() {
        let mut app = seeded(&["run the workspace tests twice"]);
        type_text(&mut app, "run the work");
        stroke(&mut app, KeyCode::Left);
        assert_eq!(app.inline_suggestion(), None);
    }

    #[test]
    fn recalling_a_prompt_suggests_nothing() {
        let mut app = seeded(&["run the workspace tests twice"]);
        stroke(&mut app, KeyCode::Up);
        assert!(!app.composer.is_empty());
        assert_eq!(app.inline_suggestion(), None);
    }

    #[test]
    fn control_keys_quit_and_cancel() {
        let mut app = app();
        type_text(&mut app, "keep this");
        let cancel = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(cancel), Some(Command::Cancel));
        assert_eq!(
            app.composer.text(),
            "keep this",
            "a cancel must not throw away the draft"
        );
        let quit = KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(quit), Some(Command::Quit));
    }

    #[test]
    fn the_quit_command_leaves_and_an_unknown_one_explains_itself() {
        let mut app = app();
        type_text(&mut app, "/quit");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Command::Quit));

        type_text(&mut app, "/nope");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.contains("/nope"), "{}", last.text);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn the_tour_prints_the_workspace_keys() {
        let mut app = app();
        type_text(&mut app, "/tour");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let text: String = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        for expected in [
            "F5",
            "F4",
            "F8",
            "Alt+Enter",
            "Ctrl+X",
            "/receipt",
            "/recipe",
        ] {
            assert!(
                text.contains(expected),
                "tour is missing {expected}: {text}"
            );
        }
        assert!(app.composer.is_empty());
    }

    #[test]
    fn whats_new_names_the_review_surface() {
        let mut app = app();
        type_text(&mut app, "/whats-new");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let text: String = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("/review"), "{text}");
        assert!(text.contains("/park"), "{text}");
        assert!(text.contains("/drafts"), "{text}");
        assert!(text.contains("/receipt"), "{text}");
        assert!(text.contains("/recipe"), "{text}");
        assert!(text.contains("/resume"), "{text}");
        assert!(text.contains("Unreleased"), "{text}");
        assert!(app.composer.is_empty());
    }

    #[test]
    fn backtab_cycles_the_approval_mode() {
        let mut app = app();
        assert_eq!(
            press(&mut app, KeyCode::BackTab),
            Some(Command::Mode(Mode::Auto))
        );
        assert_eq!(app.status.mode, Mode::Auto);
        assert_eq!(
            press(&mut app, KeyCode::BackTab),
            Some(Command::Mode(Mode::Yolo))
        );
        assert_eq!(
            press(&mut app, KeyCode::BackTab),
            Some(Command::Mode(Mode::Manual))
        );
    }

    #[test]
    fn the_mode_commands_set_the_status_line_and_reach_the_host() {
        let mut app = app();
        for (command, mode) in [
            ("/auto", Mode::Auto),
            ("/yolo", Mode::Yolo),
            ("/manual", Mode::Manual),
        ] {
            type_text(&mut app, command);
            assert_eq!(
                press(&mut app, KeyCode::Enter),
                Some(Command::Mode(mode)),
                "{command}"
            );
            assert_eq!(app.status.mode, mode, "{command}");
            assert!(
                app.status_line().contains(mode.label()),
                "{command}: {}",
                app.status_line()
            );
            assert!(app.composer.is_empty());
            assert_eq!(app.status.turn, TurnState::Idle, "a mode is not a turn");
        }
    }

    #[test]
    fn page_up_scrolls_back_and_page_down_returns_to_the_newest_line() {
        let mut app = app();
        app.page = 11;
        stroke(&mut app, KeyCode::PageUp);
        assert_eq!(app.scroll.offset(), 10);
        stroke(&mut app, KeyCode::PageUp);
        assert_eq!(app.scroll.offset(), 20);
        stroke(&mut app, KeyCode::PageDown);
        assert_eq!(app.scroll.offset(), 10);
        stroke(&mut app, KeyCode::PageDown);
        assert_eq!(app.scroll.offset(), 0);
    }

    #[test]
    fn the_wheel_moves_the_transcript_a_few_lines_at_a_time() {
        let mut app = app();
        app.wheel(true);
        assert_eq!(app.scroll.offset(), WHEEL_LINES);
        app.wheel(true);
        assert_eq!(app.scroll.offset(), WHEEL_LINES * 2);
        app.wheel(false);
        assert_eq!(app.scroll.offset(), WHEEL_LINES);
        app.wheel(false);
        app.wheel(false);
        assert_eq!(app.scroll.offset(), 0, "it stops at the newest line");
    }

    #[test]
    fn answer_text_and_tool_activity_build_the_transcript() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        app.apply(AgentEvent::Text("Looking at ".to_owned()));
        app.apply(AgentEvent::Text("the tree.".to_owned()));
        app.apply(AgentEvent::ToolStart {
            name: "shell".to_owned(),
            arguments: "{\"command\":\"ls\"}".to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "shell".to_owned(),
            output: "Cargo.toml\nsrc".to_owned(),
            is_error: false,
            execution: None,
        });
        app.apply(AgentEvent::Text("Two entries.".to_owned()));

        let rows = app.transcript.rows();
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[0].kind, RowKind::Assistant);
        assert_eq!(rows[0].text, "Looking at the tree.");
        assert_eq!(rows[1].kind, RowKind::ToolCall);
        assert_eq!(rows[1].title.as_deref(), Some("shell"));
        assert_eq!(rows[2].kind, RowKind::ToolResult);
        assert_eq!(rows[2].text, "Cargo.toml\nsrc");
        assert_eq!(rows[3].kind, RowKind::Assistant);
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn usage_and_notices_reach_the_status_and_the_transcript() {
        let mut app = app();
        app.apply(AgentEvent::Usage(Usage {
            input_tokens: 12,
            output_tokens: 5,
        }));
        app.apply(AgentEvent::Usage(Usage {
            input_tokens: 3,
            output_tokens: 1,
        }));
        assert_eq!(app.status.tokens.input_tokens, 15);
        assert_eq!(app.status.tokens.output_tokens, 6);
        assert!(
            app.accounting_line()
                .is_some_and(|line| line.contains("21 tok")),
            "{:?}",
            app.accounting_line()
        );

        app.apply(AgentEvent::StepLimit { steps: 40 });
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.contains("40"), "{}", last.text);
    }

    #[test]
    fn a_cancelled_turn_keeps_what_it_wrote() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        app.apply(AgentEvent::Text("half an answer".to_owned()));
        app.apply(AgentEvent::Cancelled);
        assert_eq!(app.status.turn, TurnState::Cancelled);
        assert_eq!(app.transcript.rows()[0].text, "half an answer");
        assert_eq!(
            app.transcript.rows().last().map(|row| row.text.as_str()),
            Some("cancelled")
        );

        let mut outcome = RunOutcome {
            text: String::new(),
            steps: 1,
            tool_calls: 0,
            stop: StopReason::Other("cancelled".to_owned()),
            usage: Usage::default(),
        };
        assert_eq!(app.finish(Ok(outcome.clone())), None);
        assert_eq!(app.status.turn, TurnState::Cancelled);

        outcome.stop = StopReason::EndTurn;
        assert_eq!(app.finish(Ok(outcome)), None);
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    #[test]
    fn a_failed_turn_says_so_in_the_transcript() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        assert_eq!(
            app.finish(Err("provider mock failed: 503".to_owned())),
            None
        );
        assert_eq!(app.status.turn, TurnState::Failed);
        let last = app.transcript.rows().last().expect("an error");
        assert_eq!(last.kind, RowKind::Error);
        assert!(last.text.contains("503"), "{}", last.text);
    }

    #[test]
    fn an_approval_request_waits_for_the_person() {
        let mut app = app();
        app.request_approval(ApprovalRequest::command("rm -rf build", Mode::Manual));
        assert_eq!(app.status.turn, TurnState::Waiting);
        assert_eq!(
            app.pending.as_ref().map(|request| request.command.as_str()),
            Some("rm -rf build")
        );
        assert!(app.status_line().contains("waiting for you"));
    }

    #[test]
    fn an_approval_request_opens_a_prompt_that_y_and_a_answer_once() {
        let mut app = app();
        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        assert!(matches!(app.modal, Some(Modal::Approval(_))));
        let command = press(&mut app, KeyCode::Char('y'));
        assert_eq!(command, Some(Command::Answer(Approval::Once)));
        assert!(app.modal.is_none());
        assert!(app.pending.is_none());
        assert_eq!(app.status.turn, TurnState::Working);

        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        assert_eq!(
            press(&mut app, KeyCode::Char('a')),
            Some(Command::Answer(Approval::Once)),
            "a is the other allow-once key"
        );
    }

    #[test]
    fn s_allows_for_the_session() {
        let mut app = app();
        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        assert_eq!(
            press(&mut app, KeyCode::Char('s')),
            Some(Command::Answer(Approval::Always))
        );
        assert!(app.modal.is_none());
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn an_approval_prompt_can_be_refused_with_d_n_or_escape() {
        for code in [KeyCode::Char('d'), KeyCode::Char('n'), KeyCode::Esc] {
            let mut app = app();
            app.request_approval(ApprovalRequest::command("rm -rf build", Mode::Auto));
            assert_eq!(
                press(&mut app, code),
                Some(Command::Answer(Approval::Deny)),
                "{code:?}"
            );
            assert!(app.modal.is_none());
        }
    }

    #[test]
    fn arrows_and_tab_move_the_highlight_and_enter_takes_it() {
        let mut app = app();
        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        assert_eq!(press(&mut app, KeyCode::Down), None);
        assert_eq!(press(&mut app, KeyCode::Tab), None);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Answer(Approval::Deny))
        );

        let mut app = self::app();
        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        assert_eq!(press(&mut app, KeyCode::Down), None);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Answer(Approval::Always))
        );
    }

    fn question(allow_freeform: bool) -> AskRequest {
        AskRequest {
            question: "Which store?".to_owned(),
            options: vec![
                AskOption {
                    label: "SQLite".to_owned(),
                    description: None,
                },
                AskOption {
                    label: "JSON".to_owned(),
                    description: None,
                },
            ],
            allow_freeform,
            multi_select: false,
        }
    }

    #[test]
    fn a_question_opens_a_prompt_and_down_enter_answers_the_second_option() {
        let mut app = app();
        app.request_question(question(false));
        assert!(matches!(app.modal, Some(Modal::Question(_))));
        assert_eq!(app.status.turn, TurnState::Waiting);
        assert!(app.status_line().contains("waiting for you"));

        assert_eq!(press(&mut app, KeyCode::Down), None);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::AnswerQuestion(QuestionReply::Choice(
                "JSON".to_owned()
            )))
        );
        assert!(app.modal.is_none());
        assert!(app.question.is_none());
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn escape_cancels_a_question() {
        let mut app = app();
        app.request_question(question(false));
        assert_eq!(
            press(&mut app, KeyCode::Esc),
            Some(Command::AnswerQuestion(QuestionReply::Cancelled))
        );
        assert!(app.modal.is_none());
        assert!(app.question.is_none());
    }

    #[test]
    fn the_trust_question_grants_and_recomposes_the_prompt() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut app = app();
        app.set_system_refresh(|| "fresh system prompt".to_owned());
        let granted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&granted);
        app.set_trust_grant(move || {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        app.prompt_trust("/work");
        assert!(matches!(app.modal, Some(Modal::Trust(_))));

        assert_eq!(
            press(&mut app, KeyCode::Char('y')),
            Some(Command::RefreshSystem("fresh system prompt".to_owned())),
            "the project instructions must reach the next turn"
        );
        assert!(granted.load(Ordering::SeqCst), "the grant was recorded");
        assert!(app.modal.is_none());
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("trusted /work"), "{}", last.text);
        assert!(last.text.contains("next launch"), "{}", last.text);
    }

    #[test]
    fn declining_the_trust_question_records_nothing_and_asks_again() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let mut app = app();
        let granted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&granted);
        app.set_trust_grant(move || {
            flag.store(true, Ordering::SeqCst);
            Ok(())
        });
        app.prompt_trust("/work");
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(!granted.load(Ordering::SeqCst), "escape must not grant");
        assert!(app.modal.is_none());

        // The default highlight declines too, so a stray Enter cannot grant.
        app.prompt_trust("/work");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(!granted.load(Ordering::SeqCst));
    }

    #[test]
    fn a_grant_that_cannot_be_written_says_so_and_keeps_the_notice_off() {
        let mut app = app();
        app.set_trust_grant(|| Err("permission denied".to_owned()));
        app.prompt_trust("/work");
        assert_eq!(press(&mut app, KeyCode::Char('y')), None);
        let last = app.transcript.rows().last().expect("an error row");
        assert!(
            last.text
                .contains("could not record trust: permission denied"),
            "{}",
            last.text
        );
    }

    #[test]
    fn without_a_host_grant_the_question_does_nothing() {
        let mut app = app();
        app.prompt_trust("/work");
        assert_eq!(press(&mut app, KeyCode::Char('y')), None);
        assert!(app.modal.is_none());
        assert!(
            !app.transcript
                .rows()
                .iter()
                .any(|row| row.text.contains("trusted")),
            "nothing must claim a grant that was never written"
        );
    }

    #[test]
    fn q_is_typed_into_the_free_text_row_instead_of_closing_it() {
        let mut app = app();
        app.request_question(question(true));
        assert_eq!(press(&mut app, KeyCode::Char('q')), None);
        assert!(
            matches!(app.modal, Some(Modal::Question(_))),
            "q must not close the prompt"
        );
        let Some(Modal::Question(modal)) = &app.modal else {
            unreachable!("the prompt is open")
        };
        assert_eq!(modal.freeform(), "q");
        assert!(modal.is_freeform_selected());
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::AnswerQuestion(QuestionReply::Freeform(
                "q".to_owned()
            )))
        );
    }

    #[test]
    fn q_is_ignored_when_the_question_refuses_free_text() {
        let mut app = app();
        app.request_question(question(false));
        assert_eq!(press(&mut app, KeyCode::Char('q')), None);
        assert!(matches!(app.modal, Some(Modal::Question(_))));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::AnswerQuestion(QuestionReply::Choice(
                "SQLite".to_owned()
            )))
        );
    }

    #[test]
    fn space_marks_options_and_enter_answers_them_all() {
        let mut app = app();
        app.request_question(AskRequest {
            multi_select: true,
            ..question(false)
        });
        assert_eq!(press(&mut app, KeyCode::Char(' ')), None);
        assert_eq!(press(&mut app, KeyCode::Down), None);
        assert_eq!(press(&mut app, KeyCode::Char(' ')), None);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::AnswerQuestion(QuestionReply::Choices(vec![
                "SQLite".to_owned(),
                "JSON".to_owned()
            ])))
        );
        assert!(app.modal.is_none());
    }

    #[test]
    fn a_modal_keeps_the_composer_to_itself() {
        let mut app = app();
        app.open_help();
        type_text(&mut app, "hello");
        assert!(
            app.composer.is_empty(),
            "typing must not reach the composer"
        );
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(app.modal.is_none());

        app.open_help();
        type_text(&mut app, "?");
        assert!(app.modal.is_none(), "? closes the keymap");
    }

    #[test]
    fn question_mark_opens_help_only_on_an_empty_draft() {
        let mut app = app();
        type_text(&mut app, "why?");
        assert!(app.modal.is_none(), "? belongs to the draft while typing");
        assert_eq!(app.composer.text(), "why?");
        app.composer.clear();
        stroke(&mut app, KeyCode::Char('?'));
        assert!(matches!(app.modal, Some(Modal::Help(_))));
    }

    #[test]
    fn the_model_commands_open_the_picker_or_switch_directly() {
        let mut app = app();
        app.set_models(ModelPicker::from_config(&niki_config::Config::default()));
        type_text(&mut app, "/model");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(matches!(app.modal, Some(Modal::Models(_))));
        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(app.modal.is_none());

        type_text(&mut app, "/model groq:llama");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::SelectModel("groq:llama".to_owned()))
        );
        assert!(app.modal.is_none());
    }

    #[test]
    fn the_theme_command_selects_a_palette_by_name_or_cycles() {
        let mut app = app();
        type_text(&mut app, "/theme mono");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.palette.name, "mono");
        assert!(app.composer.is_empty());

        type_text(&mut app, "/theme");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.palette.name, "niki", "cycling wraps from the last");

        type_text(&mut app, "/theme");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.palette.name, "high-contrast");
    }

    #[test]
    fn an_unknown_theme_says_what_is_on_offer_and_changes_nothing() {
        let mut app = app();
        type_text(&mut app, "/theme purple");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.palette.name, "niki");
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.kind, RowKind::Notice);
        for name in ["niki", "high-contrast", "colorblind", "mono"] {
            assert!(
                last.text.contains(name),
                "{name} missing from {}",
                last.text
            );
        }
    }

    #[test]
    fn the_help_command_opens_the_keymap() {
        let mut app = app();
        type_text(&mut app, "/help");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(matches!(app.modal, Some(Modal::Help(_))));
        assert!(app.composer.is_empty());
    }

    #[test]
    fn the_skills_command_lists_name_description_and_path() {
        let project = tempfile::tempdir().expect("project");
        let user = tempfile::tempdir().expect("user");
        let directory = project.path().join(".niki/skills/deploy");
        std::fs::create_dir_all(&directory).expect("skill directory");
        std::fs::write(
            directory.join("SKILL.md"),
            "---\nname: deploy\ndescription: Ship a release safely.\n---\nbody\n",
        )
        .expect("skill");

        let mut app = app();
        app.set_skills(SkillCatalog::discover(project.path(), user.path()));
        type_text(&mut app, "/skills");
        assert_eq!(press(&mut app, KeyCode::Enter), None);

        let texts: Vec<&str> = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect();
        assert!(
            texts.iter().any(|text| text.contains("deploy")
                && text.contains("Ship a release safely.")
                && text.contains("deploy/SKILL.md")),
            "{texts:?}"
        );
        assert!(
            texts
                .iter()
                .any(|text| text.starts_with("commit:") && text.contains("built-in")),
            "the built-in skills are listed too: {texts:?}"
        );
        assert!(app.composer.is_empty());
        assert_eq!(app.status.turn, TurnState::Idle, "a command is not a turn");
    }

    #[test]
    fn init_writes_the_scaffold_once_and_refreshes_the_system_prompt() {
        let project = tempfile::tempdir().expect("project");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: project.path().to_path_buf(),
        });
        app.set_system_refresh(|| "fresh system prompt".to_owned());

        type_text(&mut app, "/init");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::RefreshSystem("fresh system prompt".to_owned()))
        );
        let path = project.path().join("AGENTS.md");
        assert_eq!(
            std::fs::read_to_string(&path).expect("scaffold"),
            niki_config::instructions::SCAFFOLD
        );
        let first = app.transcript.rows().last().expect("a notice").text.clone();
        assert!(first.contains("wrote"), "{first}");

        std::fs::write(&path, "hand written").expect("edit");
        type_text(&mut app, "/init");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::RefreshSystem("fresh system prompt".to_owned()))
        );
        let second = app.transcript.rows().last().expect("a notice").text.clone();
        assert!(second.contains("already exists"), "{second}");
        assert_eq!(
            std::fs::read_to_string(&path).expect("kept"),
            "hand written"
        );
    }

    #[test]
    fn the_skills_command_reports_a_skill_it_could_not_load() {
        let project = tempfile::tempdir().expect("project");
        let user = tempfile::tempdir().expect("user");
        let directory = project.path().join(".niki/skills/broken");
        std::fs::create_dir_all(&directory).expect("skill directory");
        std::fs::write(directory.join("SKILL.md"), "# no front matter\n").expect("skill");

        let mut app = app();
        app.set_skills(SkillCatalog::discover(project.path(), user.path()));
        type_text(&mut app, "/skills");
        assert_eq!(press(&mut app, KeyCode::Enter), None);

        assert!(
            app.transcript
                .rows()
                .iter()
                .any(|row| row.text.starts_with("skipped: ") && row.text.contains("broken")),
            "{:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn skills_without_a_catalog_say_where_to_add_one() {
        let mut app = app();
        type_text(&mut app, "/skills");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.contains(".niki/skills"), "{}", last.text);
    }

    #[test]
    fn cancelling_closes_a_prompt_without_leaving_the_turn_waiting() {
        let mut app = app();
        app.request_approval(ApprovalRequest::command("cargo publish", Mode::Manual));
        let cancel = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(cancel), Some(Command::Cancel));
        assert!(app.modal.is_none());
        assert!(app.pending.is_none());
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn a_turn_that_just_started_draws_no_spinner_frame() {
        let mut app = app();
        app.status.turn = TurnState::Waiting;
        app.sync_turn_clock();
        let started = app.turn_clock.expect("the clock starts with the turn");

        assert_eq!(
            app.spinner_at(started),
            None,
            "nothing flashes on the first frame"
        );
        assert_eq!(
            app.spinner_at(started + SPINNER_DELAY - Duration::from_millis(1)),
            None,
            "the frame waits out the delay"
        );
        assert!(
            app.spinner_at(started + SPINNER_DELAY).is_some(),
            "and appears once the wait is real"
        );
        assert!(
            !app.status_line().is_empty(),
            "the busy row is drawn at once, frame or no frame"
        );
    }

    #[test]
    fn running_a_command_counts_it_under_its_canonical_name() {
        let mut app = app();
        type_text(&mut app, "/keys");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.usage().count("/help"),
            1,
            "an alias counts for the command it reaches"
        );
        press(&mut app, KeyCode::Esc);

        type_text(&mut app, "/help");
        press(&mut app, KeyCode::Enter);
        assert_eq!(app.usage().count("/help"), 2);
        press(&mut app, KeyCode::Esc);

        type_text(&mut app, "/nope");
        press(&mut app, KeyCode::Enter);
        assert_eq!(
            app.usage().count("/nope"),
            0,
            "an unknown word is not counted"
        );
    }

    #[test]
    fn the_spinner_animates_only_when_it_may() {
        let mut app = app();
        // A waiting turn keeps the state word and the spinner in the footer; a
        // working one hands both to the live row above the composer.
        app.status.turn = TurnState::Waiting;
        let first = app.spinner().expect("a frame while working");
        assert!(app.status_line().contains(first));
        app.tick();
        let second = app.spinner().expect("a frame while working");
        assert_ne!(first, second);

        app.set_motion(Motion::Reduced);
        assert_eq!(
            app.spinner(),
            Some('◌'),
            "reduced motion keeps a static marker"
        );
        assert!(app.status_line().contains('◌'));
        assert!(!app.status_line().contains('⠋'));

        app.set_motion(Motion::Full);
        app.set_glyphs(GlyphMode::Ascii);
        let frame = app.spinner().expect("a frame while working");
        assert!(frame.is_ascii(), "{frame}");
        app.set_motion(Motion::Reduced);
        assert_eq!(app.spinner(), Some('o'), "the ASCII resting glyph");
    }

    #[test]
    fn the_progress_effect_can_switch_the_spinner_off() {
        let mut app = app();
        app.status.turn = TurnState::Waiting;
        app.set_effects(Effects {
            progress: false,
            ..Effects::ALL
        });
        assert_eq!(app.spinner(), None);
        assert!(app.status_line().contains("waiting"), "the state remains");
    }

    #[test]
    fn the_activity_marker_blinks_and_holds_still_without_motion() {
        let mut app = app();
        let first = app.activity_glyph();
        assert_eq!(first, '•');
        for _ in 0..motion::ACTIVITY_TICKS {
            app.tick();
        }
        assert_eq!(app.activity_glyph(), '◦', "the bullet dims after 600 ms");

        app.set_motion(Motion::Reduced);
        assert_eq!(app.activity_glyph(), '•', "reduced motion holds it lit");

        app.set_motion(Motion::Full);
        app.set_effects(Effects {
            shimmer: false,
            ..Effects::ALL
        });
        assert_eq!(
            app.activity_glyph(),
            '•',
            "the effect off is still a marker"
        );

        app.set_effects(Effects::ALL);
        app.set_glyphs(GlyphMode::Ascii);
        app.spinner = 0;
        assert_eq!(app.activity_glyph(), '*');
    }

    #[test]
    fn the_status_line_uses_separators_the_terminal_can_draw() {
        let mut app = app();
        assert_eq!(app.status_line(), "mock:mock-model · manual · idle · /work");
        app.set_glyphs(GlyphMode::Ascii);
        assert_eq!(app.status_line(), "mock:mock-model | manual | idle | /work");
        app.set_glyphs(GlyphMode::Unicode);
        assert!(!app.status_line().is_ascii());
    }

    #[test]
    fn the_hints_drop_whole_keys_to_fit_the_width() {
        let mut app = app();
        let wide = app.hints(120);
        for hint in [
            "/ commands",
            "f1 keys",
            "f5 workspace",
            "ctrl+t transcript",
            "ctrl+d quit",
        ] {
            assert!(wide.contains(hint), "{hint}: {wide}");
        }
        let narrow = app.hints(12);
        assert!(
            niki_render::display_width(&narrow) <= 12,
            "{narrow:?} is wider than the terminal"
        );
        assert!(narrow.contains('/'), "{narrow:?}");
        assert!(!narrow.contains("ctrl+d"), "{narrow:?}");
        assert_eq!(app.hints(0), "");

        app.set_glyphs(GlyphMode::Ascii);
        assert!(app.hints(120).is_ascii());
    }

    #[test]
    fn the_workspace_command_opens_the_layout_and_lists_the_saved_sessions() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store(&temp);
        store.create("/work/one").expect("session");
        store.create("/work/two").expect("session");
        let mut app = app();
        app.attach_sessions(store);

        type_text(&mut app, "/workspace");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(app.workspace_open());
        let rail = &app.workspace().rail;
        assert!(
            rail.iter().any(|entry| entry.cwd == "/work/one")
                && rail.iter().any(|entry| entry.cwd == "/work/two"),
            "{rail:?}"
        );

        type_text(&mut app, "/workspace");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(!app.workspace_open(), "the command toggles the layout");
    }

    #[test]
    fn opening_the_workspace_keeps_the_draft_and_the_stream_keeps_the_focus() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        type_text(&mut app, "keep this");
        stroke(&mut app, KeyCode::F(5));
        assert!(app.workspace_open());
        assert_eq!(app.composer.text(), "keep this");
        assert_eq!(app.workspace().selected, Some(1));

        stroke(&mut app, KeyCode::F(7));
        assert_eq!(app.workspace().focus, Pane::Inspector);
        app.apply(AgentEvent::Text(" and one more line".to_owned()));
        assert_eq!(
            app.workspace().focus,
            Pane::Inspector,
            "new output does not pull focus away from the inspector"
        );
        assert_eq!(app.workspace().selected, Some(1), "the row stays selected");

        stroke(&mut app, KeyCode::F(5));
        assert!(!app.workspace_open());
        assert_eq!(app.composer.text(), "keep this", "closing keeps the draft");
    }

    #[test]
    fn the_alt_chords_drive_the_review_loop_without_function_keys() {
        let alt = |app: &mut App, character: char| {
            app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::ALT))
        };
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        type_text(&mut app, "keep this");

        let _ = alt(&mut app, 'w');
        assert!(app.workspace_open(), "alt+w opens the workspace");
        assert_eq!(app.composer.text(), "keep this", "no letter was typed");
        let _ = alt(&mut app, 'i');
        assert_eq!(app.workspace().focus, Pane::Inspector, "alt+i inspects");
        let _ = alt(&mut app, 'w');
        assert!(!app.workspace_open(), "alt+w closes it again");
        assert_eq!(app.composer.text(), "keep this");
    }

    #[test]
    fn the_inspection_chords_pin_and_attach_the_selected_row() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        stroke(&mut app, KeyCode::F(5));

        stroke(&mut app, KeyCode::F(8));
        assert!(app.workspace().inspector_open);
        assert_eq!(app.workspace().pinned, Some(1));
        assert_eq!(app.workspace().focus, Pane::Inspector);

        stroke(&mut app, KeyCode::F(9));
        assert!(
            app.composer.text().starts_with("[row 1 · answer]"),
            "{}",
            app.composer.text()
        );
        assert!(app.composer.text().contains("the test now passes"));
    }

    fn context_entries(app: &App) -> Vec<PaletteEntry> {
        let Some(Modal::Palette(palette)) = app.modal.as_ref() else {
            panic!("the context sheet is open");
        };
        palette
            .matches()
            .into_iter()
            .map(|(entry, _)| entry.clone())
            .collect()
    }

    #[test]
    fn enter_on_the_inspector_offers_the_actions_for_the_selected_row() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        stroke(&mut app, KeyCode::F(5));
        stroke(&mut app, KeyCode::F(7));
        assert_eq!(app.workspace().focus, Pane::Inspector);
        assert!(
            app.hints(160).contains("enter actions"),
            "the footer names the sheet: {}",
            app.hints(160)
        );

        stroke(&mut app, KeyCode::Enter);
        let entries = context_entries(&app);
        let attach = entries
            .iter()
            .find(|entry| entry.key == "attach")
            .expect("the attach action");
        assert_eq!(attach.label, "put this row in the draft");
        assert_eq!(attach.chord.as_deref(), Some("f9"));
        assert!(attach.disabled.is_none());
        let pin = entries
            .iter()
            .find(|entry| entry.key == "pin")
            .expect("the pin action");
        assert_eq!(pin.label, "pin this row");
        assert_eq!(pin.chord.as_deref(), Some("f8"));
        assert!(
            entries.iter().all(|entry| entry.key != "workspace"),
            "the sheet holds the actions for the row, not the whole registry"
        );
        assert_eq!(app.composer.text(), "", "opening writes nothing");

        stroke(&mut app, KeyCode::Esc);
        assert!(app.modal.is_none(), "escape closes the sheet");
        assert_eq!(app.composer.text(), "", "closing leaves the draft alone");
        assert_eq!(
            app.workspace().selected,
            Some(1),
            "and the cursor stays put"
        );
    }

    #[test]
    fn choosing_attach_in_the_context_sheet_writes_the_same_reference_as_f9() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        stroke(&mut app, KeyCode::F(5));
        stroke(&mut app, KeyCode::F(7));

        stroke(&mut app, KeyCode::Enter);
        stroke(&mut app, KeyCode::Enter);
        assert!(app.modal.is_none(), "choosing a row closes the sheet");
        assert!(
            app.composer.text().starts_with("[row 1 · answer]"),
            "{}",
            app.composer.text()
        );
        assert!(app.composer.text().contains("the test now passes"));
    }

    #[test]
    fn the_checks_sheet_explains_an_empty_list_and_enter_does_nothing() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(11));
        assert_eq!(app.workspace().inspector, Inspector::Checks);

        stroke(&mut app, KeyCode::Enter);
        let entries = context_entries(&app);
        let attach = entries
            .iter()
            .find(|entry| entry.key == "attach")
            .expect("the attach action");
        assert_eq!(attach.label, "use this output in prompt");
        assert_eq!(
            attach.disabled.as_deref(),
            Some("no checks recorded yet"),
            "an empty list is a reason, not a silent no-op"
        );

        stroke(&mut app, KeyCode::Enter);
        assert!(
            app.modal.is_some(),
            "enter on a disabled row leaves the sheet open"
        );
        assert_eq!(app.composer.text(), "");
    }

    #[test]
    fn the_change_sheet_speaks_about_hunks_and_offers_the_scope_switch() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        stroke(&mut app, KeyCode::Enter);

        let entries = context_entries(&app);
        let attach = entries
            .iter()
            .find(|entry| entry.key == "attach")
            .expect("the attach action");
        assert_eq!(attach.label, "ask about these lines");
        let pin = entries
            .iter()
            .find(|entry| entry.key == "pin")
            .expect("the pin action");
        assert_eq!(pin.label, "pin this hunk");
        let scope = entries
            .iter()
            .find(|entry| entry.key == "scope")
            .expect("the scope action");
        assert!(scope.disabled.is_none(), "the change view is collected");
    }

    #[test]
    fn the_receipt_lists_the_draft_and_removes_one_reference() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        stroke(&mut app, KeyCode::F(5));
        stroke(&mut app, KeyCode::F(7));
        stroke(&mut app, KeyCode::F(9));
        assert!(app.composer.text().starts_with("[row 1"));

        app.slash("/receipt");
        let Some(Modal::Receipt(receipt)) = app.modal.as_ref() else {
            panic!("the receipt is open");
        };
        assert!(
            receipt
                .facts()
                .iter()
                .any(|fact| fact.starts_with("next request")),
            "{:?}",
            receipt.facts()
        );
        assert_eq!(receipt.items().len(), 1);
        assert!(receipt.items()[0].label.starts_with("[row 1"));
        assert!(
            receipt
                .preview()
                .iter()
                .any(|line| line.contains("the test now passes")),
            "the preview is the bytes the request carries"
        );

        stroke(&mut app, KeyCode::Char('d'));
        assert!(
            matches!(app.modal, Some(Modal::Receipt(_))),
            "the sheet reopens on what is left"
        );
        assert!(app.composer.is_empty(), "the only item was the reference");
        let Some(Modal::Receipt(receipt)) = app.modal.as_ref() else {
            panic!("the receipt is still open");
        };
        assert!(receipt.items().is_empty());
        assert!(
            app.transcript
                .rows()
                .iter()
                .any(|row| row.text.contains("removed [row 1"))
        );
    }

    #[test]
    fn the_receipt_removes_an_image_chip_and_its_bytes() {
        let mut app = app();
        let image = Image::from_bytes("shot.png", png(2, 1)).expect("a png header");
        app.attach(image);
        assert!(app.composer.text().contains("[image #1: shot.png]"));

        app.slash("/receipt");
        let Some(Modal::Receipt(receipt)) = app.modal.as_ref() else {
            panic!("the receipt is open");
        };
        assert_eq!(receipt.items().len(), 1);
        assert_eq!(receipt.items()[0].label, "[image #1: shot.png]");
        assert!(receipt.items()[0].detail.contains("2×1 png"));

        stroke(&mut app, KeyCode::Char('d'));
        assert!(app.composer.is_empty());
        assert!(app.images.is_empty(), "the bytes go with the chip");
    }

    #[test]
    fn an_edited_reference_is_not_listed_or_removed() {
        let mut app = app();
        app.transcript.push_user("fix the test".to_owned());
        app.apply(AgentEvent::Text("the test now passes".to_owned()));
        stroke(&mut app, KeyCode::F(5));
        stroke(&mut app, KeyCode::F(7));
        stroke(&mut app, KeyCode::F(9));
        let edited = app
            .composer
            .text()
            .replace("the test now passes", "I changed this line");
        app.composer.restore_draft(&edited, edited.chars().count());

        app.slash("/receipt");
        let Some(Modal::Receipt(receipt)) = app.modal.as_ref() else {
            panic!("the receipt is open");
        };
        assert!(
            receipt.items().is_empty(),
            "an edited reference no longer matches its recorded text"
        );
        stroke(&mut app, KeyCode::Char('d'));
        assert_eq!(app.composer.text(), edited, "nothing is half-deleted");
    }

    #[test]
    fn the_focus_chord_cycles_only_the_panes_the_band_shows() {
        let mut app = app();
        app.transcript.push_user("a prompt".to_owned());
        stroke(&mut app, KeyCode::F(5));
        assert_eq!(app.workspace().focus, Pane::Conversation);
        stroke(&mut app, KeyCode::F(6));
        assert_eq!(app.workspace().focus, Pane::Inspector);
        stroke(&mut app, KeyCode::F(6));
        assert_eq!(
            app.workspace().focus,
            Pane::Conversation,
            "the medium band has no rail to focus"
        );
    }

    #[test]
    fn the_changes_chord_opens_the_inspector_and_collects_the_turn() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        assert!(app.workspace_open(), "f4 opens the workspace");
        assert_eq!(app.workspace().inspector, Inspector::Changes);
        assert_eq!(app.workspace().focus, Pane::Inspector);
        assert_eq!(app.workspace().scope, Scope::ThisTurn);
        assert!(app.wait_for_diff(Duration::from_secs(5)));
        let changes = app.changes().expect("a collected view");
        assert!(changes.entries.is_empty(), "a fresh turn wrote nothing");
    }

    #[test]
    fn the_change_cursor_moves_with_the_arrows_and_the_scope_chord_switches() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        collected(
            &mut app,
            change_view(&[
                ("a.rs", vec![change_hunk(1, "one")]),
                ("b.rs", vec![change_hunk(2, "two")]),
            ]),
        );
        stroke(&mut app, KeyCode::Down);
        assert_eq!(app.workspace().file, 1);
        stroke(&mut app, KeyCode::Down);
        assert_eq!(app.workspace().file, 1, "the cursor stops at the last hunk");
        stroke(&mut app, KeyCode::Up);
        assert_eq!(app.workspace().file, 0);

        stroke(&mut app, KeyCode::PageDown);
        assert!(app.workspace().scroll > 0, "a page moves the change view");
        stroke(&mut app, KeyCode::PageUp);
        assert_eq!(app.workspace().scroll, 0);

        stroke(&mut app, KeyCode::F(3));
        assert_eq!(app.workspace().scope, Scope::WorkingTree);
        let _ = app.wait_for_diff(Duration::from_secs(5));
        stroke(&mut app, KeyCode::F(3));
        assert_eq!(app.workspace().scope, Scope::AllFiles);
        let _ = app.wait_for_diff(Duration::from_secs(5));
        stroke(&mut app, KeyCode::F(3));
        assert_eq!(app.workspace().scope, Scope::ThisTurn);
        let _ = app.wait_for_diff(Duration::from_secs(5));
    }

    #[test]
    fn the_refresh_chord_expands_the_selected_all_files_entry() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        let mut set = change_view(&[("a.rs", Vec::new()), ("b.rs", Vec::new())]);
        set.scope = Scope::AllFiles;
        app.workspace.scope = Scope::AllFiles;
        collected(&mut app, set);
        assert_eq!(app.workspace().file, 0);

        stroke(&mut app, KeyCode::Down);
        assert_eq!(app.workspace().file, 1, "the list moves file to file");
        stroke(&mut app, KeyCode::F(7));
        assert_eq!(app.workspace().expanded.as_deref(), Some("b.rs"));
        let _ = app.wait_for_diff(Duration::from_secs(5));
    }

    #[test]
    fn the_change_chords_pin_and_attach_the_selected_hunk() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        collected(
            &mut app,
            change_view(&[("src/a.rs", vec![change_hunk(1, "changed")])]),
        );

        stroke(&mut app, KeyCode::F(8));
        let anchor = app.workspace().anchor.clone().expect("a pinned hunk");
        assert_eq!(anchor.range_label(), "src/a.rs:1");
        assert_eq!(
            app.workspace().anchor_state(app.changes().expect("a view")),
            AnchorState::Fresh(anchor)
        );

        stroke(&mut app, KeyCode::F(9));
        assert_eq!(
            app.composer.text(),
            "[src/a.rs:1  agent]\n+changed\n",
            "the exact text the model receives"
        );
    }

    #[test]
    fn attaching_a_moved_hunk_names_both_ranges() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        collected(
            &mut app,
            change_view(&[("src/a.rs", vec![change_hunk(1, "changed")])]),
        );
        stroke(&mut app, KeyCode::F(8));
        collected(
            &mut app,
            change_view(&[("src/a.rs", vec![change_hunk(40, "changed")])]),
        );
        stroke(&mut app, KeyCode::F(9));
        assert!(
            app.composer
                .text()
                .starts_with("[moved from src/a.rs:1 to src/a.rs:40]\n"),
            "{}",
            app.composer.text()
        );
    }

    #[test]
    fn a_stale_pin_is_refused_rather_than_silently_moved() {
        let mut app = app();
        stroke(&mut app, KeyCode::F(4));
        let _ = app.wait_for_diff(Duration::from_secs(5));
        collected(
            &mut app,
            change_view(&[("src/a.rs", vec![change_hunk(1, "changed")])]),
        );
        stroke(&mut app, KeyCode::F(8));
        collected(
            &mut app,
            change_view(&[("src/a.rs", vec![change_hunk(9, "different")])]),
        );
        stroke(&mut app, KeyCode::F(9));
        assert_eq!(app.composer.text(), "");
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("changed; f8 re-pins"), "{}", last.text);
    }

    #[test]
    fn escape_gives_back_the_maximized_inspector_a_layer_at_a_time() {
        let mut app = app();
        app.transcript.push_user("a prompt".to_owned());
        stroke(&mut app, KeyCode::F(5));
        stroke(&mut app, KeyCode::F(10));
        assert!(app.workspace().maximized);
        assert_eq!(app.workspace().focus, Pane::Inspector);

        stroke(&mut app, KeyCode::Esc);
        assert!(!app.workspace().maximized);
        assert_eq!(app.workspace().focus, Pane::Inspector);

        stroke(&mut app, KeyCode::Esc);
        assert!(!app.workspace().inspector_open);
        assert_eq!(app.workspace().focus, Pane::Conversation);
    }

    #[test]
    fn the_palette_ranks_exact_names_and_explains_a_disabled_action() {
        let mut app = app();
        app.transcript.push_user("a prompt".to_owned());
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char('p'), KeyModifiers::CONTROL));
        assert!(matches!(app.modal, Some(Modal::Palette(_))));

        for character in "inspect".chars() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let entry = match &app.modal {
            Some(Modal::Palette(palette)) => palette.selected_entry().cloned().expect("a row"),
            _ => panic!("the palette closed"),
        };
        assert_eq!(entry.key, "inspect");
        assert_eq!(entry.disabled.as_deref(), Some("workspace is closed"));

        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(
            matches!(app.modal, Some(Modal::Palette(_))),
            "a disabled row keeps the palette open"
        );

        for _ in 0.."inspect".len() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
        }
        for character in "workspace".chars() {
            let _ = app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
        }
        let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
        assert!(app.modal.is_none(), "Enter runs the chosen command");
        assert!(app.workspace_open(), "the command row opened the layout");
    }

    #[test]
    fn the_footer_starts_with_keys_then_shows_the_accounting() {
        let mut app = app();
        assert!(!app.started());
        assert!(app.accounting_line().is_none());

        type_text(&mut app, "hi");
        press(&mut app, KeyCode::Enter);
        assert!(app.started(), "sending a prompt begins the session");

        app.apply(AgentEvent::Usage(Usage {
            input_tokens: 4,
            output_tokens: 2,
        }));
        assert_eq!(app.accounting_line().as_deref(), Some("6 tok"));
    }

    #[test]
    fn a_notice_does_not_start_the_session() {
        let mut app = app();
        app.apply(AgentEvent::Notice("warning: not trusted".to_owned()));
        assert!(!app.started());
    }

    #[test]
    fn the_title_names_the_project_and_the_state() {
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: PathBuf::from("/work/demo"),
        });
        assert_eq!(app.title(), "demo — idle");
        app.status.turn = TurnState::Working;
        assert_eq!(app.title(), "demo — working");

        app.status.turn = TurnState::Waiting;
        assert_eq!(app.title(), "● demo — needs you");
        for _ in 0..5 {
            app.tick();
        }
        assert_eq!(app.title(), "○ demo — needs you", "the marker blinks");

        app.set_motion(Motion::Reduced);
        assert_eq!(
            app.title(),
            "● demo — needs you",
            "reduced motion holds the marker lit"
        );
        app.set_glyphs(GlyphMode::Ascii);
        assert_eq!(app.title(), "* demo - needs you");
    }

    #[test]
    fn the_title_strips_control_characters_from_the_path() {
        let app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: PathBuf::from("/work/bad\u{1b}]0;pwned\u{7}"),
        });
        assert!(!app.title().contains('\u{1b}'), "{:?}", app.title());
        assert!(!app.title().contains('\u{7}'), "{:?}", app.title());
    }

    #[test]
    fn the_composer_grows_with_its_text_up_to_a_limit() {
        let mut app = app();
        assert_eq!(app.composer_height(), 2);
        for line in 0..10 {
            if line > 0 {
                let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
            }
            type_text(&mut app, "x");
        }
        assert_eq!(app.composer_height(), MAX_COMPOSER_LINES + 1);
    }

    #[test]
    fn marks_follow_the_glyph_mode() {
        let mut app = app();
        assert_eq!(app.marks().user, "›");
        app.set_glyphs(GlyphMode::Ascii);
        assert_eq!(app.marks().user, ">");
        assert_eq!(app.palette.name, "niki");
    }

    #[test]
    fn clear_starts_a_new_session_without_dropping_the_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("first session").to_owned();
        let id = app.sessions.as_ref().expect("store").list().expect("list")[0]
            .id
            .clone();
        app.sessions
            .as_ref()
            .expect("store")
            .append(&id, "user", "keep me")
            .expect("append");

        type_text(&mut app, "/clear");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::ClearApprovals)
        );

        let second = app.session_id().expect("second session").to_owned();
        assert_ne!(first, second, "a new session id");
        assert_eq!(app.transcript.rows().len(), 1, "the view is empty again");
        assert_eq!(app.transcript.rows()[0].kind, RowKind::Notice);
        assert!(
            app.transcript.rows()[0].text.contains("fresh session"),
            "{}",
            app.transcript.rows()[0].text
        );
        let store = app.sessions.as_ref().expect("store");
        assert_eq!(store.list().expect("list").len(), 2, "the store keeps both");
        let kept = store.load(&id).expect("load");
        assert_eq!(kept.len(), 1, "clearing the view deletes nothing");
        assert_eq!(kept[0].content, "keep me");
    }

    #[test]
    fn fork_copies_the_current_session_and_opens_the_copy() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("session").to_owned();
        let id = app.sessions.as_ref().expect("store").list().expect("list")[0]
            .id
            .clone();
        app.sessions
            .as_ref()
            .expect("store")
            .append(&id, "user", "the original")
            .expect("append");

        type_text(&mut app, "/fork");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));

        let second = app.session_id().expect("session").to_owned();
        assert_ne!(first, second, "the copy is a new session");
        let store = app.sessions.as_ref().expect("store");
        let copied = store
            .find(&second)
            .expect("find")
            .expect("the copy is stored");
        assert!(copied.messages >= 1, "the copy kept the original messages");
        // Opening the copy replays its rows, so the transcript names it.
        assert!(
            app.transcript
                .rows()
                .iter()
                .any(|row| row.text.contains(&format!("resumed {second}"))),
            "{:?}",
            app.transcript
                .rows()
                .iter()
                .map(|row| &row.text)
                .collect::<Vec<_>>()
        );
        assert!(
            app.transcript
                .rows()
                .iter()
                .any(|row| row.text.contains(&format!("forked {second} from {first}"))),
            "the notice names both sessions"
        );
    }

    #[test]
    fn fork_takes_a_saved_session_by_id() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let mine = app.session_id().expect("session").to_owned();
        type_text(&mut app, &format!("/fork {mine}"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        let opened = app.session_id().expect("session").to_owned();
        assert_ne!(opened, mine, "the copy is what opens, not the source");
    }

    #[test]
    fn archive_hides_the_current_session_and_starts_fresh() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("session").to_owned();

        type_text(&mut app, "/archive");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::ClearApprovals)
        );

        let second = app.session_id().expect("session").to_owned();
        assert_ne!(first, second, "a fresh session takes over");
        let store = app.sessions.as_ref().expect("store");
        assert!(
            !store
                .list_active()
                .expect("list")
                .iter()
                .any(|summary| summary.id.as_str() == first),
            "the archived session leaves the active list"
        );
        assert!(
            store.find(&first).expect("find").is_some(),
            "archiving deletes nothing"
        );
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains(&first), "{}", last.text);
        assert!(last.text.contains("started"), "{}", last.text);
    }

    #[test]
    fn archive_of_another_session_keeps_this_one_open() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let current = app.session_id().expect("session").to_owned();
        let other = app
            .sessions
            .as_ref()
            .expect("store")
            .create("/work/other")
            .expect("create");

        type_text(&mut app, &format!("/archive {}", other.as_str()));
        assert_eq!(press(&mut app, KeyCode::Enter), None);

        assert_eq!(app.session_id(), Some(current.as_str()), "still open");
        let store = app.sessions.as_ref().expect("store");
        assert!(
            !store
                .list_active()
                .expect("list")
                .iter()
                .any(|summary| summary.id.as_str() == other.as_str()),
            "the named session is archived"
        );
    }

    #[test]
    fn fork_and_archive_wait_for_a_running_turn() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        app.status.turn = TurnState::Working;
        type_text(&mut app, "/fork");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(
            last.text.contains("waits until the turn finishes"),
            "{}",
            last.text
        );
    }

    #[test]
    fn compact_folds_older_rows_after_the_agent_reports_a_compaction() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let id = app.sessions.as_ref().expect("store").list().expect("list")[0]
            .id
            .clone();
        app.sessions
            .as_ref()
            .expect("store")
            .append(&id, "user", "stored")
            .expect("append");
        for index in 0..(COMPACT_KEEP_ROWS + 8) {
            app.transcript.push_user(format!("row {index}"));
        }

        app.compacted(
            Ok(Compaction {
                replaced: 8,
                summary_tokens: 42,
            }),
            false,
        );

        let rows = app.transcript.rows();
        assert_eq!(rows.len(), COMPACT_KEEP_ROWS + 1, "kept rows and a notice");
        assert_eq!(rows[0].text, "row 8", "the oldest rows left the view");
        let last = rows.last().expect("notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.contains("compacted 8 messages"), "{}", last.text);
        assert!(last.text.contains("42 token summary"), "{}", last.text);
        assert_eq!(
            app.sessions
                .as_ref()
                .expect("store")
                .load(&id)
                .expect("load")
                .len(),
            1,
            "compaction never writes or deletes stored messages"
        );
    }

    #[test]
    fn a_compaction_that_replaced_nothing_leaves_the_view_untouched() {
        let mut app = app();
        for index in 0..(COMPACT_KEEP_ROWS + 8) {
            app.transcript.push_user(format!("row {index}"));
        }
        let before: Vec<String> = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.clone())
            .collect();

        app.compacted(Ok(Compaction::default()), false);

        let after: Vec<String> = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.clone())
            .collect();
        assert_eq!(after[..before.len()], before[..], "no row moved");
        let last = app.transcript.rows().last().expect("notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.contains("nothing to compact"), "{}", last.text);
    }

    #[test]
    fn a_recap_is_one_notice_row_and_the_turn_ends() {
        let mut app = app();
        app.status.turn = TurnState::Working;

        app.recapped(Ok("You asked for the parser fix; it is done.".to_owned()));

        assert_eq!(app.status.turn, TurnState::Idle);
        assert_eq!(app.transcript.rows().len(), 1);
        let last = app.transcript.rows().last().expect("a notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(
            last.text.starts_with("recap: You asked for the parser fix"),
            "{}",
            last.text
        );
    }

    #[test]
    fn an_empty_recap_says_why_and_a_failed_one_is_an_error() {
        let mut app = app();
        app.recapped(Ok(String::new()));
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("nothing to recap yet"), "{}", last.text);

        let mut failed = self::app();
        failed.recapped(Err("provider scripted failed: 503".to_owned()));
        let last = failed.transcript.rows().last().expect("an error");
        assert_eq!(last.kind, RowKind::Error);
        assert!(last.text.contains("503"), "{}", last.text);
        assert_eq!(failed.status.turn, TurnState::Idle);
    }

    #[test]
    fn a_provider_error_keeps_the_view_and_shows_the_error() {
        let mut app = app();
        for index in 0..(COMPACT_KEEP_ROWS + 8) {
            app.transcript.push_user(format!("row {index}"));
        }
        let before = app.transcript.rows().len();

        app.compacted(Err("provider scripted failed: 503".to_owned()), false);

        assert_eq!(app.transcript.rows().len(), before + 1);
        let last = app.transcript.rows().last().expect("error");
        assert_eq!(last.kind, RowKind::Error);
        assert!(last.text.contains("503"), "{}", last.text);
    }

    #[test]
    fn a_fallback_compaction_says_it_had_no_model() {
        let mut app = app();
        for index in 0..(COMPACT_KEEP_ROWS + 2) {
            app.transcript.push_user(format!("row {index}"));
        }
        app.compacted(
            Ok(Compaction {
                replaced: 4,
                summary_tokens: 9,
            }),
            true,
        );
        let last = app.transcript.rows().last().expect("notice");
        assert!(
            last.text.contains("compacted 4 messages without a model"),
            "{}",
            last.text
        );
        assert!(last.text.contains("9 token summary"), "{}", last.text);
    }

    #[test]
    fn the_context_command_asks_for_a_report_and_prints_it() {
        let mut app = app();
        type_text(&mut app, "/context");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Command::Context));
        assert_eq!(app.status.turn, TurnState::Working);

        app.show_context(
            ContextReport {
                messages: 3,
                estimated_tokens: 1_234,
                last_input_tokens: 900,
                last_output_tokens: 120,
                steps: 2,
            },
            SessionUsage {
                input_tokens: 1_000,
                output_tokens: 234,
                steps: 2,
            },
        );

        assert_eq!(app.status.turn, TurnState::Idle);
        let last = app.transcript.rows().last().expect("notice");
        assert_eq!(last.kind, RowKind::Notice);
        for expected in [
            "3 messages",
            "1,234 estimated tokens",
            "2 steps",
            "1,234 session tokens",
        ] {
            assert!(last.text.contains(expected), "{expected}: {}", last.text);
        }
        let accounting = app.accounting_line().expect("accounting after /context");
        assert!(accounting.contains("ctx 1,234 tok"), "{accounting}");
        assert!(accounting.contains("1,234 tok"), "{accounting}");
    }

    #[test]
    fn the_rail_names_a_pending_approval_and_folding_it_keeps_the_request() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root,
        });
        app.attach_sessions(store(&temp));
        app.toggle_workspace();
        app.status.turn = TurnState::Waiting;
        app.pending = Some(ApprovalRequest::command("cargo test", Mode::Manual));
        app.workspace.rail = app.rail_entries();

        let entry = app.workspace.rail.first().expect("the current session");
        assert_eq!(entry.state, RailState::Waiting("cargo test".to_owned()));

        app.workspace.focus = Pane::Rail;
        app.workspace.rail_selected = 0;
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('x'), KeyModifiers::CONTROL)),
            None
        );
        assert_eq!(app.workspace.rail[0].state, RailState::Hidden);
        assert!(
            app.pending.is_some(),
            "dismissal must not answer the request"
        );
        assert!(
            app.transcript
                .rows()
                .last()
                .expect("notice")
                .text
                .contains("still pending"),
            "{}",
            app.transcript.rows().last().expect("notice").text
        );

        app.workspace.rail = app.rail_entries();
        assert_eq!(
            app.workspace.rail[0].state,
            RailState::Hidden,
            "a refresh must not bring the folded marker back"
        );
    }

    #[test]
    fn a_rail_row_opens_only_a_session_with_the_same_root_and_keeps_the_pin() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("session").to_owned();
        let store = app.sessions.as_ref().expect("store");
        let second = store.create(&root).expect("second session");
        let elsewhere = store.create("/elsewhere").expect("other root");

        let anchor = Anchor {
            path: "src/app.rs".to_owned(),
            fingerprint: "fingerprint".to_owned(),
            old_start: 1,
            new_start: 1,
            new_end: 4,
        };
        app.toggle_workspace();
        app.workspace.anchor = Some(anchor.clone());
        app.workspace.selected = Some(0);
        app.workspace.focus = Pane::Rail;

        let at = |app: &mut App, id: &str| {
            app.workspace.rail = app.rail_entries();
            app.workspace
                .rail
                .iter()
                .position(|entry| entry.id == id)
                .expect("the session is in the rail")
        };

        let index = at(&mut app, second.as_str());
        app.workspace.rail_selected = index;
        assert!(
            matches!(
                app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
                Some(Command::LoadHistory(_))
            ),
            "Enter on a same-root row resumes it"
        );
        assert_eq!(app.session_id(), Some(second.as_str()));
        assert!(
            app.workspace.anchor.is_none(),
            "a new session starts unpinned"
        );

        let index = at(&mut app, &first);
        app.workspace.rail_selected = index;
        assert!(matches!(
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            Some(Command::LoadHistory(_))
        ));
        assert_eq!(app.session_id(), Some(first.as_str()));
        assert_eq!(
            app.workspace.anchor,
            Some(anchor),
            "the pin returns with its session"
        );

        let index = at(&mut app, elsewhere.as_str());
        app.workspace.rail_selected = index;
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)),
            None,
            "a different root cannot be resumed in this process"
        );
        assert_eq!(app.session_id(), Some(first.as_str()));
        assert!(
            app.transcript
                .rows()
                .last()
                .expect("notice")
                .text
                .contains("niki --root"),
            "{}",
            app.transcript.rows().last().expect("notice").text
        );
    }

    #[test]
    fn resume_lists_sessions_and_rebuilds_the_selected_one() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut earlier = app();
        earlier.attach_sessions(store(&temp));
        let id = earlier.session_id().expect("session").to_owned();

        type_text(&mut earlier, "hello");
        assert_eq!(
            press(&mut earlier, KeyCode::Enter),
            Some(Command::Submit("hello".to_owned()))
        );
        earlier.apply(AgentEvent::Text("hi there".to_owned()));
        assert_eq!(earlier.finish(Ok(outcome())), None);

        type_text(&mut earlier, "/resume");
        assert_eq!(press(&mut earlier, KeyCode::Enter), None);
        assert!(
            earlier
                .transcript
                .rows()
                .iter()
                .any(|row| row.kind == RowKind::Notice && row.text.contains(&id)),
            "the listing names the session"
        );

        let mut next = app();
        next.attach_sessions(store(&temp));
        assert_ne!(
            next.session_id(),
            Some(id.as_str()),
            "a fresh launch starts its own session"
        );
        type_text(&mut next, "/resume 2");
        assert!(matches!(
            press(&mut next, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));

        assert_eq!(next.session_id(), Some(id.as_str()));
        let rows = next.transcript.rows();
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::User && row.text == "hello"),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::Assistant && row.text == "hi there"),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::Notice && row.text.contains("resumed")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.text.contains("left after turn 1 · finished")),
            "{rows:?}"
        );
    }

    #[test]
    fn a_restart_reopens_the_saved_selection_and_last_check() {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().canonicalize().expect("root");
        let mut earlier = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.clone(),
        });
        earlier.attach_sessions(store(&temp));
        let id = earlier.session_id().expect("session").to_owned();
        earlier.workspace.open = true;
        earlier.workspace.inspector = Inspector::Checks;
        earlier.workspace.scope = Scope::AllFiles;
        earlier.checks.push(CheckRecord::from_error(
            1,
            "1.1".to_owned(),
            "cargo test".to_owned(),
            root.clone(),
            "boom",
            0,
        ));
        earlier.remember_workspace();

        let mut next = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root,
        });
        next.attach_sessions(store(&temp));
        assert!(next.workspace_memory.is_empty(), "a restart starts cold");
        type_text(&mut next, &format!("/resume {id}"));
        assert!(matches!(
            press(&mut next, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        assert!(next.workspace.open, "the layout reopens with the session");
        assert_eq!(next.workspace.inspector, Inspector::Checks);
        assert_eq!(next.workspace.scope, Scope::AllFiles);
        let rows = next.transcript.rows();
        assert!(
            rows.iter()
                .any(|row| row.text.contains("last check: cargo test · error")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.text.contains("recorded before this restart")),
            "{rows:?}"
        );
    }

    #[test]
    fn resume_reports_images_the_media_directory_lost() {
        let temp = tempfile::tempdir().expect("tempdir");
        let sessions = store(&temp);
        let session = sessions.create(temp.path()).expect("create");
        let mut bytes = vec![137, 80, 78, 71, 13, 10, 26, 10];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&2u32.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        let image = Image::from_bytes("shot.png", bytes).expect("a png header");
        sessions
            .append_with_images(&session, "user", "look", &[image])
            .expect("append");
        sessions
            .append(&session, "assistant", "seen")
            .expect("append");
        std::fs::remove_dir_all(sessions.media_dir().expect("media")).expect("remove media");

        let mut app = app();
        app.attach_sessions(sessions);
        type_text(&mut app, &format!("/resume {}", session.as_str()));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        let last = app.transcript.rows().last().expect("notice").text.clone();
        assert!(last.contains("attached image"), "{last}");
    }

    #[test]
    fn resume_names_a_session_it_cannot_find() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let current = app.session_id().expect("session").to_owned();

        type_text(&mut app, "/resume 9");
        assert_eq!(press(&mut app, KeyCode::Enter), None);

        assert_eq!(app.session_id(), Some(current.as_str()));
        let last = app.transcript.rows().last().expect("notice");
        assert!(last.text.contains("no saved session 9"), "{}", last.text);
    }

    #[test]
    fn threads_browses_filters_and_resumes_the_chosen_session() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut earlier = app();
        earlier.attach_sessions(store(&temp));

        let deploy = earlier.session_id().expect("session").to_owned();
        type_text(&mut earlier, "deploy the site");
        assert_eq!(
            press(&mut earlier, KeyCode::Enter),
            Some(Command::Submit("deploy the site".to_owned()))
        );
        earlier.apply(AgentEvent::Text("done".to_owned()));
        assert_eq!(earlier.finish(Ok(outcome())), None);

        type_text(&mut earlier, "/clear");
        assert_eq!(
            press(&mut earlier, KeyCode::Enter),
            Some(Command::ClearApprovals)
        );
        let parser = earlier.session_id().expect("second session").to_owned();
        type_text(&mut earlier, "fix the parser");
        assert_eq!(
            press(&mut earlier, KeyCode::Enter),
            Some(Command::Submit("fix the parser".to_owned()))
        );
        earlier.apply(AgentEvent::Text("patched".to_owned()));
        assert_eq!(earlier.finish(Ok(outcome())), None);

        let mut next = app();
        next.attach_sessions(store(&temp));
        let own = next.session_id().expect("own session").to_owned();

        type_text(&mut next, "/threads");
        assert_eq!(press(&mut next, KeyCode::Enter), None);
        let entries = match &next.modal {
            Some(Modal::Threads(picker)) => picker.entries().to_vec(),
            other => panic!("expected the session browser, got {other:?}"),
        };
        assert_eq!(entries.len(), 3, "the own session and the two earlier ones");
        let row = entries
            .iter()
            .find(|entry| entry.id == deploy)
            .expect("the deploy session");
        assert_eq!(row.preview, "deploy the site");
        assert_eq!(row.message_label(), "2 messages");
        assert_eq!(row.cwd, "/work");
        assert!(
            entries
                .iter()
                .any(|entry| entry.id == own && entry.preview == niki_tui_modals::NO_PROMPT),
            "a session with no prompt shows the placeholder: {entries:?}"
        );
        assert!(entries.iter().any(|entry| entry.id == parser));

        assert_eq!(press(&mut next, KeyCode::Esc), None);
        assert!(next.modal.is_none(), "escape closes without choosing");
        assert_eq!(next.session_id(), Some(own.as_str()));

        type_text(&mut next, "/threads");
        assert_eq!(press(&mut next, KeyCode::Enter), None);
        type_text(&mut next, "DePlOy");
        assert!(matches!(
            press(&mut next, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));

        assert!(next.modal.is_none());
        assert_eq!(next.session_id(), Some(deploy.as_str()));
        let rows = next.transcript.rows();
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::User && row.text == "deploy the site"),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::Assistant && row.text == "done"),
            "{rows:?}"
        );
    }

    #[test]
    fn archived_sessions_are_hidden_from_the_pickers_but_resume_by_id_still_works() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let own = app.session_id().expect("session").to_owned();

        let archived = {
            let store = store(&temp);
            let archived = store.create("/work").expect("session");
            store.append(&archived, "user", "old news").expect("append");
            store.set_archived(&archived, true).expect("archive");
            archived
        };

        type_text(&mut app, "/threads");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let entries = match &app.modal {
            Some(Modal::Threads(picker)) => picker.entries().to_vec(),
            other => panic!("expected the session browser, got {other:?}"),
        };
        assert_eq!(
            entries.len(),
            1,
            "only the live session is offered: {entries:?}"
        );
        assert!(entries.iter().any(|entry| entry.id == own));
        assert!(!entries.iter().any(|entry| entry.id == archived.as_str()));
        assert_eq!(press(&mut app, KeyCode::Esc), None);

        type_text(&mut app, "/resume");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let notices: Vec<&str> = app
            .transcript
            .rows()
            .iter()
            .filter(|row| row.kind == RowKind::Notice)
            .map(|row| row.text.as_str())
            .collect();
        assert!(
            notices.iter().any(|text| text.contains(&own)),
            "{notices:?}"
        );
        assert!(
            !notices.iter().any(|text| text.contains(archived.as_str())),
            "{notices:?}"
        );

        type_text(&mut app, &format!("/resume {archived}"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        assert_eq!(app.session_id(), Some(archived.as_str()));
        assert!(
            app.transcript
                .rows()
                .iter()
                .any(|row| row.kind == RowKind::User && row.text == "old news"),
            "{:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn tools_lists_every_registered_name() {
        let mut app = app();
        app.set_tools(vec![
            "read_file".to_owned(),
            "shell".to_owned(),
            "mcp__fixture__echo".to_owned(),
        ]);
        type_text(&mut app, "/tools");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let listed: Vec<&str> = app
            .transcript
            .rows()
            .iter()
            .map(|row| row.text.as_str())
            .collect();
        assert_eq!(listed, ["read_file", "shell", "mcp__fixture__echo"]);
        assert!(
            app.transcript
                .rows()
                .iter()
                .all(|row| row.kind == RowKind::Notice)
        );
    }

    #[test]
    fn version_names_the_product() {
        let mut app = app();
        type_text(&mut app, "/version");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        let last = app.transcript.rows().last().expect("notice");
        assert_eq!(last.kind, RowKind::Notice);
        assert!(last.text.starts_with("Niki Agent "), "{}", last.text);
        assert!(
            last.text.contains(env!("CARGO_PKG_VERSION")),
            "{}",
            last.text
        );
    }

    #[test]
    fn a_finished_turn_is_appended_to_the_session_store() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let id = app.sessions.as_ref().expect("store").list().expect("list")[0]
            .id
            .clone();

        type_text(&mut app, "list the files");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("list the files".to_owned()))
        );
        app.apply(AgentEvent::Text("Looking.".to_owned()));
        app.apply(AgentEvent::ToolStart {
            name: "shell".to_owned(),
            arguments: "{\"command\":\"ls\"}".to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "shell".to_owned(),
            output: "a.txt".to_owned(),
            is_error: false,
            execution: None,
        });
        assert_eq!(app.finish(Ok(outcome())), None);

        let messages = app
            .sessions
            .as_ref()
            .expect("store")
            .load(&id)
            .expect("load");
        let records: Vec<(&str, &str)> = messages
            .iter()
            .map(|message| (message.role.as_str(), message.content.as_str()))
            .collect();
        assert_eq!(
            records,
            [
                ("user", "list the files"),
                ("assistant", "Looking."),
                ("tool_call", "shell\n{\"command\":\"ls\"}"),
                ("tool_result", "shell\na.txt"),
            ]
        );
    }

    #[test]
    fn a_finished_image_turn_stores_the_bytes_beside_the_row() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let id = app.sessions.as_ref().expect("store").list().expect("list")[0]
            .id
            .clone();
        let path = image_file(&temp, "shot.png");

        app.handle_paste(path.to_str().expect("utf8 path"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::SubmitImages { .. })
        ));
        app.apply(AgentEvent::Text("I see it.".to_owned()));
        assert_eq!(app.finish(Ok(outcome())), None);

        let messages = app
            .sessions
            .as_ref()
            .expect("store")
            .load(&id)
            .expect("load");
        assert_eq!(messages[0].images.len(), 1, "the prompt row keeps it");
        assert_eq!(messages[0].content, "[image #1: shot.png]");
        let dir = app
            .sessions
            .as_ref()
            .expect("store")
            .media_dir()
            .expect("media dir");
        assert!(
            SessionStore::image(&dir, &messages[0].images[0]).is_some(),
            "the bytes are readable back"
        );
    }

    #[test]
    fn a_typing_run_undoes_with_one_key_and_redo_brings_it_back() {
        let mut app = app();
        type_text(&mut app, "fix the");
        let undo = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL);
        assert_eq!(app.handle_key(undo), None);
        assert_eq!(app.composer.text(), "", "the whole run comes back at once");

        assert_eq!(app.handle_key(undo), None);
        assert!(
            app.transcript
                .rows()
                .last()
                .is_some_and(|row| row.text.contains("nothing to undo")),
            "the second undo says so instead of guessing"
        );

        let redo = KeyEvent::new(
            KeyCode::Char('z'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        );
        assert_eq!(app.handle_key(redo), None);
        assert_eq!(app.composer.text(), "fix the");

        assert_eq!(app.handle_key(undo), None);
        let alt = KeyEvent::new(KeyCode::Char('z'), KeyModifiers::ALT);
        assert_eq!(app.handle_key(alt), None, "alt+z is the fallback redo");
        assert_eq!(app.composer.text(), "fix the");
    }

    #[test]
    fn an_unsent_draft_waits_in_the_session_it_was_typed_in() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("session").to_owned();

        type_text(&mut app, "half a thought");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Some(Command::ClearApprovals)
        );
        assert!(app.composer.is_empty(), "the new session starts clean");
        assert_ne!(app.session_id(), Some(first.as_str()));

        type_text(&mut app, &format!("/resume {first}"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        assert_eq!(app.session_id(), Some(first.as_str()));
        assert_eq!(app.composer.text(), "half a thought");
    }

    #[test]
    fn a_blank_draft_is_not_kept_and_a_sent_one_is_forgotten() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let first = app.session_id().expect("session").to_owned();

        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Some(Command::ClearApprovals)
        );
        type_text(&mut app, "  ");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL)),
            Some(Command::ClearApprovals)
        );

        type_text(&mut app, &format!("/resume {first}"));
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(_))
        ));
        assert!(app.composer.is_empty(), "whitespace is not a draft");
    }

    /// A 2×1 PNG: signature and IHDR. [`Image`] reads the header only.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&width.to_be_bytes());
        bytes.extend_from_slice(&height.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes
    }

    fn image_file(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, png(2, 1)).expect("write a png");
        path
    }

    #[test]
    fn a_paste_that_is_one_image_path_becomes_an_attachment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "shot.png");
        let mut app = app();
        app.handle_paste(path.to_str().expect("utf8 path"));
        assert_eq!(app.composer.text(), "[image #1: shot.png]");
        match press(&mut app, KeyCode::Enter) {
            Some(Command::SubmitImages { text, images }) => {
                assert_eq!(text, "[image #1: shot.png]");
                assert_eq!(images.len(), 1);
                assert_eq!((images[0].width, images[0].height), (2, 1));
            }
            other => panic!("expected an image turn, got {other:?}"),
        }
    }

    #[test]
    fn a_paste_of_two_image_paths_attaches_both() {
        let dir = tempfile::tempdir().expect("tempdir");
        let first = image_file(&dir, "a.png");
        let second = image_file(&dir, "b.png");
        let mut app = app();
        app.handle_paste(&format!("{}\n{}", first.display(), second.display()));
        assert_eq!(app.composer.text(), "[image #1: a.png][image #2: b.png]");
        match press(&mut app, KeyCode::Enter) {
            Some(Command::SubmitImages { images, .. }) => assert_eq!(images.len(), 2),
            other => panic!("expected two images, got {other:?}"),
        }
    }

    #[test]
    fn a_paste_of_a_text_path_stays_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("notes.txt");
        std::fs::write(&path, b"hello").expect("write");
        let mut app = app();
        app.handle_paste(path.to_str().expect("utf8 path"));
        assert_eq!(app.composer.text(), path.to_str().expect("utf8 path"));
        assert!(app.images.is_empty());
    }

    #[test]
    fn a_paste_mixing_an_image_and_a_sentence_stays_text() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "shot.png");
        let mut app = app();
        app.handle_paste(&format!("look at {}\nand this too", path.display()));
        assert!(app.images.is_empty());
        assert!(app.composer.text().starts_with("look at "));
    }

    #[test]
    fn deleting_half_of_a_chip_drops_its_image() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "shot.png");
        let mut app = app();
        app.handle_paste(path.to_str().expect("utf8 path"));
        app.set_draft("[image #1: sh");
        match press(&mut app, KeyCode::Enter) {
            Some(Command::Submit(text)) => assert_eq!(text, "[image #1: sh"),
            other => panic!("expected text only, got {other:?}"),
        }
    }

    #[test]
    fn the_image_line_names_each_attachment() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "shot.png");
        let mut app = app();
        app.handle_paste(path.to_str().expect("utf8 path"));
        assert_eq!(
            app.attachment_line(),
            Some(format!("shot.png  2×1 png  {} B", png(2, 1).len()))
        );
    }

    #[test]
    fn the_image_command_attaches_and_then_lists() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "hero.png");
        let mut app = app();
        type_text(&mut app, &format!("/image {}", path.display()));
        stroke(&mut app, KeyCode::Enter);
        assert_eq!(app.composer.text(), "[image #1: hero.png]");
        app.set_draft("");
        type_text(&mut app, "/image");
        stroke(&mut app, KeyCode::Enter);
        let notice = app
            .transcript
            .rows()
            .last()
            .expect("a notice row")
            .text
            .clone();
        assert!(notice.contains("hero.png  "), "{notice}");
    }

    #[test]
    fn clearing_the_draft_forgets_its_images() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = image_file(&dir, "shot.png");
        let mut app = app();
        app.handle_paste(path.to_str().expect("utf8 path"));
        assert!(app.attachment_line().is_some());
        stroke(&mut app, KeyCode::Esc);
        assert!(app.composer.is_empty());
        assert!(app.images.is_empty());
        assert_eq!(app.attachment_height(), 0);
    }

    #[test]
    fn a_long_paste_collapses_to_a_chip_and_is_put_back_on_send() {
        let mut app = app();
        let pasted = "x".repeat(2_000);
        app.handle_paste(&pasted);
        assert_eq!(app.composer.text(), "[pasted #1, 1 line]");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(pasted.clone())),
            "the model receives the whole paste"
        );
    }

    #[test]
    fn a_multi_line_paste_collapses_and_keeps_its_line_count() {
        let mut app = app();
        let pasted = (0..40)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        app.handle_paste(&pasted);
        assert_eq!(app.composer.text(), "[pasted #1, 40 lines]");
    }

    #[test]
    fn two_pastes_are_two_chips_and_expand_in_place() {
        let mut app = app();
        let first = "a".repeat(500);
        let second = "b".repeat(500);
        app.handle_paste(&first);
        type_text(&mut app, " and ");
        app.handle_paste(&second);
        assert_eq!(
            app.composer.text(),
            "[pasted #1, 1 line] and [pasted #2, 1 line]".to_owned()
        );
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(format!("{first} and {second}")))
        );
    }

    #[test]
    fn a_cleared_composer_forgets_its_pastes_and_numbers_from_one() {
        let mut app = app();
        app.handle_paste(&"x".repeat(500));
        assert_eq!(app.composer.text(), "[pasted #1, 1 line]");
        stroke(&mut app, KeyCode::Esc);
        assert!(app.composer.is_empty());
        app.handle_paste(&"y".repeat(500));
        assert_eq!(app.composer.text(), "[pasted #1, 1 line]");
    }

    #[test]
    fn a_chip_the_person_edited_is_sent_as_written() {
        let mut app = app();
        app.handle_paste(&"x".repeat(500));
        app.composer.clear();
        type_text(&mut app, "keep this");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("keep this".to_owned())),
            "nothing matches, so nothing is expanded"
        );
    }

    #[test]
    fn a_paste_keeps_its_text_literally_and_never_sends() {
        let mut app = app();
        let pasted = "fn main() {\n    println!(\"hi\");\n}\n:wq";
        app.handle_paste(pasted);
        assert!(app.transcript.is_empty(), "a paste is not a turn");
        assert_eq!(app.status.turn, TurnState::Idle);
        assert_eq!(app.composer.text(), pasted);
        assert_eq!(app.composer.line_count(), 4);
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(pasted.to_owned()))
        );
    }

    #[test]
    fn a_paste_during_a_turn_waits_in_the_composer_like_typed_text() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        app.handle_paste("next\nprompt");
        assert_eq!(app.composer.text(), "next\nprompt");
        assert!(app.transcript.is_empty());
        assert_eq!(app.status.turn, TurnState::Working);
    }

    #[test]
    fn a_paste_is_dropped_while_a_modal_owns_the_keys() {
        let mut app = app();
        app.open_help();
        app.handle_paste("ignored");
        assert!(app.composer.is_empty());
    }

    #[test]
    fn enter_queues_while_a_turn_runs_and_the_turn_end_starts_the_first_one() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "first queued");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(
            app.composer.is_empty(),
            "the queued prompt leaves the draft"
        );
        type_text(&mut app, "second queued");
        assert_eq!(press(&mut app, KeyCode::Enter), None);

        assert_eq!(app.queued().len(), 2);
        assert!(
            app.status_line().contains("queued 2"),
            "{}",
            app.status_line()
        );
        assert!(
            app.transcript
                .rows()
                .iter()
                .all(|row| row.kind != RowKind::User),
            "a queued prompt is not a sent message: {:?}",
            app.transcript.rows()
        );
        assert_eq!(app.status.turn, TurnState::Working, "nothing was started");

        assert_eq!(
            app.finish(Ok(outcome())),
            Some(Command::Submit("first queued".to_owned())),
            "the turn ended, so the first queued prompt starts"
        );
        assert_eq!(app.queued().len(), 1);
        assert_eq!(app.status.turn, TurnState::Working);
        assert_eq!(
            app.transcript.rows().last().map(|row| row.text.as_str()),
            Some("first queued")
        );
        assert!(
            app.status_line().contains("queued 1"),
            "{}",
            app.status_line()
        );
    }

    #[test]
    fn a_cancelled_turn_discards_the_queue() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "waiting");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.queued().len(), 1);

        assert_eq!(press(&mut app, KeyCode::Esc), Some(Command::Cancel));
        assert!(app.queued().is_empty(), "a stopped turn discards its queue");
        assert!(
            !app.status_line().contains("queued"),
            "{}",
            app.status_line()
        );
    }

    #[test]
    fn clear_and_quit_discard_the_queue() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "waiting");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        type_text(&mut app, "/quit");
        assert_eq!(press(&mut app, KeyCode::Enter), Some(Command::Quit));
        assert!(app.queued().is_empty());

        let mut app = self::app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "waiting");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.finish(Err("boom".to_owned())), None);
        assert_eq!(app.status.turn, TurnState::Failed);
        assert_eq!(app.queued().len(), 1, "a failed turn keeps the queue");

        type_text(&mut app, "/clear");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::ClearApprovals)
        );
        assert!(app.queued().is_empty());
    }

    #[test]
    fn alt_enter_steers_a_running_turn_without_starting_a_second_one() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        app.apply(AgentEvent::Text("half an answer".to_owned()));

        type_text(&mut app, "also check the tests");
        let key = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
        assert_eq!(
            app.handle_key(key),
            Some(Command::Steer("also check the tests".to_owned()))
        );
        assert!(app.composer.is_empty());
        assert_eq!(app.status.turn, TurnState::Working, "no second turn starts");
        assert!(app.queued().is_empty(), "a steer is not queued");
        let rows = app.transcript.rows();
        assert_eq!(rows[1].kind, RowKind::User);
        assert_eq!(rows[1].text, "also check the tests");

        let control = KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL);
        type_text(&mut app, "and the docs");
        assert_eq!(
            app.handle_key(control),
            Some(Command::Steer("and the docs".to_owned())),
            "ctrl+enter steers when the terminal reports it"
        );
    }

    #[test]
    fn a_second_escape_restores_the_last_prompt_and_drops_its_rows() {
        let mut app = app();
        type_text(&mut app, "fix the parser");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("fix the parser".to_owned()))
        );
        app.apply(AgentEvent::Text("patched".to_owned()));
        assert_eq!(app.finish(Ok(outcome())), None);
        assert_eq!(app.transcript.rows().len(), 3, "prompt, answer and summary");

        assert_eq!(press(&mut app, KeyCode::Esc), None, "the first one arms it");
        assert!(app.composer.is_empty());
        assert_eq!(app.transcript.rows().len(), 3, "one press changes nothing");

        assert_eq!(press(&mut app, KeyCode::Esc), Some(Command::Rewind));
        assert_eq!(app.composer.text(), "fix the parser");
        assert_eq!(app.composer.row_col(), (0, 14), "the cursor ends after it");
        assert!(
            app.transcript
                .rows()
                .iter()
                .all(|row| row.kind != RowKind::User),
            "{:?}",
            app.transcript.rows()
        );
        assert_eq!(app.transcript.rows().len(), 0, "the answer goes with it");
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    #[test]
    fn a_single_escape_does_not_backtrack() {
        let mut app = app();
        type_text(&mut app, "keep me");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("keep me".to_owned()))
        );
        assert_eq!(app.finish(Ok(outcome())), None);

        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(app.composer.is_empty(), "the draft stays empty");
        assert_eq!(
            app.transcript.rows().len(),
            2,
            "the prompt and the summary: {:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn a_second_escape_after_the_window_only_arms_the_backtrack_again() {
        let mut app = app();
        type_text(&mut app, "too late");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("too late".to_owned()))
        );
        app.status.turn = TurnState::Idle;
        app.last_escape = Some(Instant::now() - BACKTRACK_WINDOW - Duration::from_millis(1));

        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert_eq!(app.transcript.rows().len(), 1);
        assert!(app.composer.is_empty());
    }

    #[test]
    fn a_bang_line_runs_under_the_policy_without_the_model() {
        let mut app = app();
        app.status.mode = Mode::Yolo;
        type_text(&mut app, "!printf hello");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Shell("printf hello".to_owned()))
        );
        assert!(app.composer.is_empty());
        assert_eq!(
            app.status.turn,
            TurnState::Idle,
            "a shell line is not a turn"
        );
        let rows = app.transcript.rows();
        assert_eq!(rows.len(), 1, "the call row; the result is the host's");
        assert_eq!(rows[0].kind, RowKind::ToolCall);
        assert_eq!(rows[0].title.as_deref(), Some("shell"));
        assert_eq!(rows[0].text, r#"{"command":"printf hello"}"#);

        app.apply(AgentEvent::ToolEnd {
            name: "shell".to_owned(),
            output: "exit_code: 0\n--- stdout ---\nhello\n".to_owned(),
            is_error: false,
            execution: None,
        });
        assert_eq!(app.transcript.rows().len(), 2);
        assert_eq!(app.transcript.rows()[1].kind, RowKind::ToolResult);
    }

    #[test]
    fn a_bang_line_in_auto_runs_only_when_the_allow_list_permits_it() {
        let mut app = app();
        app.status.mode = Mode::Auto;
        type_text(&mut app, "!printf hi");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(
            app.transcript.rows().last().map(|row| row.kind),
            Some(RowKind::Error),
            "auto asks for a command it cannot permit, and nobody can answer"
        );

        let mut permitted = self::app();
        permitted.status.mode = Mode::Auto;
        permitted.set_allow_list(AllowList::parse("printf *"));
        type_text(&mut permitted, "!printf hi");
        assert_eq!(
            press(&mut permitted, KeyCode::Enter),
            Some(Command::Shell("printf hi".to_owned()))
        );
    }

    #[test]
    fn a_bang_line_in_manual_asks_when_someone_can_answer() {
        let mut app = app();
        app.set_approver(true);
        type_text(&mut app, "!cargo publish");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(matches!(app.modal, Some(Modal::Approval(_))));
        assert_eq!(app.status.turn, TurnState::Idle, "no turn is waiting");
        assert!(
            app.transcript.is_empty(),
            "the call is shown only once it may run: {:?}",
            app.transcript.rows()
        );

        assert_eq!(
            press(&mut app, KeyCode::Char('y')),
            Some(Command::Shell("cargo publish".to_owned()))
        );
        assert!(app.modal.is_none());
        let rows = app.transcript.rows();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, RowKind::ToolCall);
    }

    #[test]
    fn a_session_answer_covers_the_program_until_clear() {
        let mut app = app();
        app.set_approver(true);
        type_text(&mut app, "!cargo publish");
        assert_eq!(press(&mut app, KeyCode::Enter), None, "manual asks first");
        assert_eq!(
            press(&mut app, KeyCode::Char('s')),
            Some(Command::Shell("cargo publish".to_owned()))
        );

        type_text(&mut app, "!cargo test");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Shell("cargo test".to_owned())),
            "the same program does not ask again"
        );
        assert!(app.modal.is_none());
        assert!(
            !app.allow.permits("cargo test"),
            "the session rule never reaches the configured allow-list"
        );

        type_text(&mut app, "!git status");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(
            matches!(app.modal, Some(Modal::Approval(_))),
            "a different program still asks"
        );
        assert_eq!(press(&mut app, KeyCode::Char('d')), None);
        assert!(app.modal.is_none());
        assert!(
            app.transcript
                .rows()
                .last()
                .is_some_and(|row| row.kind == RowKind::Error && row.text.contains("not approved")),
            "the denial is recorded like any refused `!` line"
        );

        type_text(&mut app, "/clear");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::ClearApprovals)
        );
        type_text(&mut app, "!cargo publish");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(
            matches!(app.modal, Some(Modal::Approval(_))),
            "/clear forgets the session rule"
        );
    }

    #[test]
    fn a_bang_line_in_manual_with_no_approver_is_refused() {
        let mut app = app();
        type_text(&mut app, "!touch refused.txt");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(app.modal.is_none(), "nobody could answer a prompt");
        let rows = app.transcript.rows();
        assert_eq!(rows.len(), 2, "the call and the refusal: {rows:?}");
        assert_eq!(rows[0].kind, RowKind::ToolCall);
        assert_eq!(rows[1].kind, RowKind::Error);
        assert!(rows[1].text.contains("nobody to ask"), "{}", rows[1].text);
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    #[test]
    fn a_bang_with_only_whitespace_does_nothing() {
        let mut app = app();
        type_text(&mut app, "!   ");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(app.transcript.is_empty());
        assert!(app.modal.is_none());
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    #[test]
    fn view_commands_wait_for_the_running_turn() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        for command in ["/clear", "/compact", "/context", "/resume", "/threads"] {
            type_text(&mut app, command);
            assert_eq!(press(&mut app, KeyCode::Enter), None);
            let last = app.transcript.rows().last().expect("notice");
            assert!(
                last.text.contains("waits until the turn finishes"),
                "{command}: {}",
                last.text
            );
        }
        assert_eq!(app.session_id(), None, "nothing was cleared or resumed");
    }

    fn card_fields(app: &mut App) -> Vec<(String, String)> {
        app.open_status();
        let Some(Modal::Status(card)) = app.modal.take() else {
            panic!("the status card is open");
        };
        card.fields()
            .iter()
            .map(|field| (field.label.clone(), field.value.clone()))
            .collect()
    }

    fn value<'a>(fields: &'a [(String, String)], label: &str) -> Option<&'a str> {
        fields
            .iter()
            .find(|(name, _)| name == label)
            .map(|(_, value)| value.as_str())
    }

    #[test]
    fn the_status_command_opens_and_closes_the_card_without_a_transcript_row() {
        let mut app = app();
        let before = app.transcript.rows().len();
        type_text(&mut app, "/status");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(matches!(app.modal, Some(Modal::Status(_))));
        assert!(app.composer.is_empty());
        assert_eq!(app.transcript.rows().len(), before, "no row was added");
        assert_eq!(app.status.turn, TurnState::Idle);

        assert_eq!(press(&mut app, KeyCode::Esc), None);
        assert!(app.modal.is_none(), "escape closes the card");

        app.open_status();
        stroke(&mut app, KeyCode::Char('q'));
        assert!(app.modal.is_none(), "q closes the card");

        app.open_status();
        assert!(matches!(app.modal, Some(Modal::Status(_))));
        app.open_status();
        assert!(app.modal.is_none(), "opening it again closes it");
        assert_eq!(app.transcript.rows().len(), before);
    }

    #[test]
    fn the_status_card_reports_the_state_the_app_holds() {
        let temp = tempfile::tempdir().expect("tempdir");
        let project = tempfile::tempdir().expect("project");
        let user = tempfile::tempdir().expect("user");
        let directory = project.path().join(".niki/skills/deploy");
        std::fs::create_dir_all(&directory).expect("skill directory");
        std::fs::write(
            directory.join("SKILL.md"),
            "---\nname: deploy\ndescription: Ship a release safely.\n---\nbody\n",
        )
        .expect("skill");

        let mut app = app();
        app.attach_sessions(store(&temp));
        let session = format!("{} new", app.session_id().expect("session"));
        let skills = SkillCatalog::discover(project.path(), user.path());
        let skill_count = skills.list().len().to_string();
        app.set_skills(skills);
        app.set_tools(vec![
            "read_file".to_owned(),
            "mcp__fixture__echo".to_owned(),
            "mcp__fixture__clock".to_owned(),
        ]);
        app.set_session_file("/home/me/.niki/sessions.db");
        app.status.context_window = Some(8_000);
        app.set_context(
            ContextReport {
                messages: 2,
                estimated_tokens: 1_000,
                last_input_tokens: 900,
                last_output_tokens: 100,
                steps: 1,
            },
            SessionUsage {
                input_tokens: 900,
                output_tokens: 100,
                steps: 1,
            },
        );
        let client = format!("niki {}", env!("CARGO_PKG_VERSION"));

        let fields = card_fields(&mut app);
        assert_eq!(value(&fields, "model"), Some("mock:mock-model"));
        assert_eq!(value(&fields, "provider"), Some("mock"));
        assert_eq!(value(&fields, "mode"), Some("manual"));
        assert_eq!(value(&fields, "session"), Some(session.as_str()));
        assert_eq!(
            value(&fields, "session file"),
            Some("/home/me/.niki/sessions.db")
        );
        assert_eq!(value(&fields, "workspace"), Some("/work"));
        assert_eq!(value(&fields, "tokens"), Some("1,000 / 8,000 (13%)"));
        assert_eq!(value(&fields, "skills"), Some(skill_count.as_str()));
        assert_ne!(
            skill_count, "0",
            "the catalog the test discovered is not empty"
        );
        assert_eq!(value(&fields, "mcp tools"), Some("2"));
        assert_eq!(value(&fields, "client"), Some(client.as_str()));
    }

    #[test]
    fn the_status_card_says_what_it_does_not_know_and_omits_absent_mcp_tools() {
        let mut app = app();
        app.set_tools(vec!["read_file".to_owned(), "shell".to_owned()]);
        let fields = card_fields(&mut app);
        assert!(
            !fields.iter().any(|(label, _)| label == "mcp tools"),
            "no MCP tools, so no line: {fields:?}"
        );
        assert_eq!(value(&fields, "tokens"), Some("not measured yet"));
        assert_eq!(value(&fields, "session"), Some("not saved"));
        assert_eq!(value(&fields, "session file"), Some("unknown"));
    }

    #[test]
    fn a_finished_turn_closes_with_one_summary_row() {
        let mut app = app();
        type_text(&mut app, "fix the parser");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("fix the parser".to_owned()))
        );
        app.apply(AgentEvent::Text("patched".to_owned()));
        let mut outcome = outcome();
        outcome.usage = Usage {
            input_tokens: 12,
            output_tokens: 2_800,
        };
        assert_eq!(app.finish(Ok(outcome)), None);

        let last = app.transcript.rows().last().expect("a summary");
        assert_eq!(last.kind, RowKind::Summary);
        assert!(last.text.starts_with("done"), "{}", last.text);
        assert!(last.text.contains("2.8k out"), "{}", last.text);
        assert!(
            !last.text.contains("file changed"),
            "no file was written: {}",
            last.text
        );
    }

    #[test]
    fn a_stopped_turn_closes_with_a_stopped_summary() {
        let mut app = app();
        type_text(&mut app, "write something long");
        let _ = press(&mut app, KeyCode::Enter);
        app.apply(AgentEvent::Text("half an answer".to_owned()));
        app.apply(AgentEvent::Cancelled);
        let mut cancelled = outcome();
        cancelled.stop = StopReason::Other("cancelled".to_owned());
        assert_eq!(app.finish(Ok(cancelled)), None);

        let rows = app.transcript.rows();
        assert_eq!(rows[rows.len() - 2].text, "cancelled", "the notice stays");
        assert_eq!(rows[rows.len() - 1].kind, RowKind::Summary);
        assert!(rows[rows.len() - 1].text.starts_with("stopped"));

        let closing = rows.len();
        assert_eq!(app.finish(Ok(outcome())), None);
        assert_eq!(
            app.transcript.rows().len(),
            closing,
            "a turn is summarised once: {:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn a_failed_turn_closes_with_a_failed_summary_after_the_error() {
        let mut app = app();
        type_text(&mut app, "do the thing");
        let _ = press(&mut app, KeyCode::Enter);
        app.apply(AgentEvent::Text("part of an answer".to_owned()));
        assert_eq!(
            app.finish(Err("provider mock failed: 503".to_owned())),
            None
        );

        let rows = app.transcript.rows();
        let last = rows.last().expect("a summary");
        assert_eq!(last.kind, RowKind::SummaryFailed);
        assert!(last.text.starts_with("failed"), "{}", last.text);
        assert!(last.text.contains("503"), "{}", last.text);
        assert!(
            last.text.contains("send a new prompt to continue"),
            "{}",
            last.text
        );
        assert!(
            rows.iter()
                .any(|row| row.kind == RowKind::Error && row.text.contains("503")),
            "the full message stays in the transcript"
        );
    }

    #[test]
    fn no_turn_ran_so_no_summary_is_written() {
        let mut app = app();
        assert_eq!(app.finish(Ok(outcome())), None);
        assert!(
            app.transcript.rows().is_empty(),
            "{:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn each_file_written_in_a_turn_counts_once() {
        let mut app = app();
        type_text(&mut app, "write it twice");
        let _ = press(&mut app, KeyCode::Enter);
        for _ in 0..2 {
            app.apply(AgentEvent::ToolStart {
                name: "write_file".to_owned(),
                arguments: r#"{"file_path":"src/a.rs","content":"x"}"#.to_owned(),
            });
            app.apply(AgentEvent::ToolEnd {
                name: "write_file".to_owned(),
                output: "wrote src/a.rs".to_owned(),
                is_error: false,
                execution: None,
            });
        }
        app.apply(AgentEvent::ToolStart {
            name: "edit_file".to_owned(),
            arguments: r#"{"path":"src/b.rs","old_text":"a","new_text":"b"}"#.to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "edit_file".to_owned(),
            output: "edited src/b.rs".to_owned(),
            is_error: false,
            execution: None,
        });
        let mut outcome = outcome();
        outcome.tool_calls = 3;
        assert_eq!(app.finish(Ok(outcome)), None);

        let text = app
            .transcript
            .rows()
            .last()
            .expect("a summary")
            .text
            .clone();
        assert!(text.contains("2 files changed"), "{text}");
        assert!(text.contains("3 tool calls"), "{text}");
    }

    #[test]
    fn a_failed_write_does_not_count_as_a_changed_file() {
        let mut app = app();
        type_text(&mut app, "try to write");
        let _ = press(&mut app, KeyCode::Enter);
        app.apply(AgentEvent::ToolStart {
            name: "write_file".to_owned(),
            arguments: r#"{"file_path":"/etc/passwd","content":"x"}"#.to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "write_file".to_owned(),
            output: "refused: outside the workspace".to_owned(),
            is_error: true,
            execution: None,
        });
        let mut outcome = outcome();
        outcome.tool_calls = 1;
        assert_eq!(app.finish(Ok(outcome)), None);

        let text = app
            .transcript
            .rows()
            .last()
            .expect("a summary")
            .text
            .clone();
        assert!(!text.contains("file changed"), "{text}");
        assert!(text.contains("1 tool call"), "{text}");
    }

    #[test]
    fn a_summary_is_view_furniture_and_stays_out_of_the_session() {
        let mut app = app();
        app.transcript.push_user("hello");
        app.transcript.push_summary("done · 14s");
        app.transcript.push_failed_summary("failed · 12s");
        assert!(persisted(&app.transcript.rows()[1]).is_none());
        assert!(persisted(&app.transcript.rows()[2]).is_none());
    }

    #[test]
    fn up_takes_a_queued_prompt_back_out_of_the_queue() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "first queued");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        type_text(&mut app, "second queued");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert_eq!(app.queued().len(), 2);

        stroke(&mut app, KeyCode::Up);
        assert_eq!(
            app.composer.text(),
            "second queued",
            "the newest comes back"
        );
        assert_eq!(app.queued().len(), 1);
        assert_eq!(app.queued()[0], "first queued");

        stroke(&mut app, KeyCode::Up);
        assert_eq!(app.queued().len(), 1, "a draft is not taken back over");
    }

    #[test]
    fn the_footer_offers_the_take_back_once_something_is_queued() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        assert!(!app.status_line().contains("queued"), "nothing queued yet");
        type_text(&mut app, "waiting");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(
            app.status_line().contains("queued 1"),
            "{}",
            app.status_line()
        );
        assert!(
            app.hints(80).contains("takes one back"),
            "{}",
            app.hints(80)
        );

        stroke(&mut app, KeyCode::Up);
        assert!(
            !app.hints(80).contains("takes one back"),
            "the queue is empty again: {}",
            app.hints(80)
        );
    }

    #[test]
    fn the_take_back_hint_survives_a_narrow_footer() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        type_text(&mut app, "waiting");
        assert_eq!(press(&mut app, KeyCode::Enter), None);
        assert!(
            app.hints(16).contains("takes one back"),
            "{}",
            app.hints(16)
        );
    }

    #[test]
    fn a_draft_with_invisible_characters_is_cleaned_before_it_is_sent() {
        let mut app = app();
        app.composer.insert_str("summarise");
        app.composer.insert_str("\u{E0049}\u{E0047}");
        assert_eq!(press(&mut app, KeyCode::Enter), None, "nothing is sent");
        assert_eq!(
            app.composer.text(),
            "summarise",
            "the draft is the clean one"
        );
        let notice = app.transcript.rows().last().expect("a notice");
        assert_eq!(notice.kind, RowKind::Notice);
        assert!(
            notice.text.contains("2 invisible characters"),
            "{}",
            notice.text
        );
        assert!(notice.text.contains("press enter again"), "{}", notice.text);

        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("summarise".to_owned())),
            "the second enter sends what the person saw"
        );
    }

    #[test]
    fn a_steer_is_cleaned_too() {
        let mut app = app();
        app.status.turn = TurnState::Working;
        app.composer.insert_str("also check\u{200B}the tests");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            None,
            "the invisible character is reported first"
        );
        assert_eq!(app.composer.text(), "also checkthe tests");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::CONTROL)),
            Some(Command::Steer("also checkthe tests".to_owned()))
        );
    }

    #[test]
    fn a_clean_draft_is_sent_on_the_first_enter() {
        let mut app = app();
        type_text(&mut app, "no tricks");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("no tricks".to_owned()))
        );
        assert!(
            app.transcript
                .rows()
                .iter()
                .all(|row| row.kind != RowKind::Notice),
            "no notice for a clean draft: {:?}",
            app.transcript.rows()
        );
    }

    #[test]
    fn the_footer_json_names_the_session_and_leaves_unknown_facts_out() {
        let mut app = app();
        app.set_branch(Some("niki-agent".to_owned()));
        app.status.writes = WriteAccess::Deny;
        let json: serde_json::Value =
            serde_json::from_str(&app.status_script_json()).expect("valid JSON");
        assert_eq!(json["schema"], 1);
        assert_eq!(json["model"]["id"], "mock:mock-model");
        assert_eq!(json["model"]["provider"], "mock");
        assert_eq!(json["workspace"]["cwd"], "/work");
        assert_eq!(json["workspace"]["git_branch"], "niki-agent");
        assert_eq!(json["mode"]["approval"], "manual");
        assert_eq!(json["mode"]["writes"], "read-only");
        assert_eq!(json["turn"]["state"], "idle");
        assert_eq!(json["queue"]["length"], 0);
        assert_eq!(json["version"], env!("CARGO_PKG_VERSION"));
        assert!(
            json.get("session").is_none(),
            "a session id the store never issued is omitted"
        );
        assert!(
            json.get("context").is_none(),
            "a context reading the agent never reported is omitted"
        );
    }

    #[test]
    fn the_footer_json_reports_a_known_context_share() {
        let mut app = app();
        app.status.context = Some(niki_agent::ContextReport {
            estimated_tokens: 41_000,
            ..niki_agent::ContextReport::default()
        });
        app.status.context_window = Some(100_000);
        let json: serde_json::Value =
            serde_json::from_str(&app.status_script_json()).expect("valid JSON");
        assert_eq!(json["context"]["window_size"], 100_000);
        assert_eq!(json["context"]["used_percentage"], 41);
    }

    #[test]
    fn a_configured_footer_program_replaces_the_status_line_once_per_state() {
        let mut app = app();
        app.set_status_line(
            Some("sh"),
            &["-c".to_owned(), "printf 'on branch %s' \"$PWD\"".to_owned()],
        );
        app.sync_status_script();
        assert!(
            app.status_script_pending(),
            "the first state runs the program"
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !app.poll_status_script() {
            assert!(
                std::time::Instant::now() < deadline,
                "the footer program never answered"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(app.status_script_lines().len(), 1);
        assert!(app.status_script_lines()[0].starts_with("on branch "));

        // The same state runs nothing: an idle session stays idle.
        app.sync_status_script();
        assert!(!app.status_script_pending());
    }

    #[test]
    fn an_unconfigured_footer_program_leaves_the_builtin_lines() {
        let mut app = app();
        app.set_status_line(None, &[]);
        app.sync_status_script();
        assert!(app.status_script_lines().is_empty());
        assert!(!app.status_script_pending());
        assert!(!app.poll_status_script());
    }

    #[test]
    fn a_saved_turn_drops_the_new_marker_from_the_session() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let id = app.session_id().expect("session").to_owned();
        type_text(&mut app, "hello");
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit("hello".to_owned()))
        );
        assert_eq!(app.finish(Ok(outcome())), None);
        let fields = card_fields(&mut app);
        assert_eq!(value(&fields, "session"), Some(id.as_str()));
    }

    fn tool_start(name: &str, arguments: &str) -> AgentEvent {
        AgentEvent::ToolStart {
            name: name.to_owned(),
            arguments: arguments.to_owned(),
        }
    }

    fn tool_end(name: &str, output: &str, is_error: bool) -> AgentEvent {
        AgentEvent::ToolEnd {
            name: name.to_owned(),
            output: output.to_owned(),
            is_error,
            execution: None,
        }
    }

    #[test]
    fn repeated_tool_names_get_distinct_journaled_call_ids() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let session = app.session.as_ref().expect("session").clone();
        type_text(&mut app, "look");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(_))
        ));

        app.apply(tool_start("read_file", r#"{"file_path":"a"}"#));
        app.apply(tool_end("read_file", "alpha", false));
        app.apply(tool_start("read_file", r#"{"file_path":"b"}"#));
        app.apply(tool_end("read_file", "refused", true));
        assert_eq!(app.finish(Ok(outcome())), None);

        let store = app.sessions.as_ref().expect("store");
        let events = store.events(&session).expect("events");
        let kinds: Vec<&str> = events.iter().map(|event| event.kind.as_str()).collect();
        assert_eq!(
            kinds,
            [
                "turn_start",
                "tool_start",
                "tool_end",
                "tool_start",
                "tool_end",
                "turn_end"
            ]
        );
        let starts: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "tool_start")
            .collect();
        assert_eq!(starts[0].call_id.as_deref(), Some("1.1"));
        assert_eq!(starts[1].call_id.as_deref(), Some("1.2"));
        let ends: Vec<_> = events
            .iter()
            .filter(|event| event.kind == "tool_end")
            .collect();
        assert_eq!(ends[0].call_id.as_deref(), Some("1.1"));
        assert_eq!(ends[1].call_id.as_deref(), Some("1.2"));
        assert!(ends[0].payload.contains("alpha"));
        assert!(ends[1].payload.contains("\"is_error\":true"));
    }

    #[test]
    fn a_duplicate_tool_end_does_not_write_a_second_result() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let session = app.session.as_ref().expect("session").clone();
        type_text(&mut app, "look");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(_))
        ));
        app.apply(tool_start("shell", r#"{"command":"true"}"#));
        app.apply(tool_end("shell", "done", false));
        app.apply(tool_end("shell", "done", false));
        assert_eq!(app.finish(Ok(outcome())), None);

        let store = app.sessions.as_ref().expect("store");
        let events = store.events(&session).expect("events");
        let ends = events
            .iter()
            .filter(|event| event.kind == "tool_end")
            .count();
        assert_eq!(ends, 1, "the duplicate end has no start left to pair with");
    }

    #[test]
    fn a_turn_end_reports_why_it_stopped() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let session = app.session.as_ref().expect("session").clone();
        type_text(&mut app, "hello");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(_))
        ));
        assert_eq!(app.finish(Err("provider died".to_owned())), None);

        let store = app.sessions.as_ref().expect("store");
        let events = store.events(&session).expect("events");
        let end = events.last().expect("an end");
        assert_eq!(end.kind, "turn_end");
        assert!(
            end.payload.contains("\"reason\":\"error\""),
            "{}",
            end.payload
        );
    }

    #[test]
    fn a_finished_shell_line_does_not_fabricate_a_call() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        app.attach_sessions(store(&temp));
        let session = app.session.as_ref().expect("session").clone();
        type_text(&mut app, "run it");
        assert!(matches!(
            press(&mut app, KeyCode::Enter),
            Some(Command::Submit(_))
        ));
        // A `!` line arrives as an end with no start.
        app.apply(tool_end("shell", "done", false));
        assert_eq!(app.finish(Ok(outcome())), None);

        let store = app.sessions.as_ref().expect("store");
        let events = store.events(&session).expect("events");
        assert!(
            events.iter().all(|event| event.kind != "tool_end"),
            "an unmatched end must not invent a call"
        );
    }

    fn shell_check(app: &mut App, exit: i32, output: &str) {
        app.apply(AgentEvent::ToolStart {
            name: "shell".to_owned(),
            arguments: r#"{"command":"cargo test"}"#.to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "shell".to_owned(),
            output: output.to_owned(),
            // A nonzero exit is a completed tool call; the badge must read the
            // process outcome, not this flag.
            is_error: false,
            execution: Some(CommandOutcome {
                command: "cargo test".to_owned(),
                cwd: PathBuf::from("/work"),
                exit_code: Some(exit),
                duration_ms: 25,
                stdout_bytes: u64::try_from(output.len()).unwrap_or(u64::MAX),
                stderr_bytes: 0,
                stdout_truncated: false,
                stderr_truncated: false,
            }),
        });
    }

    #[test]
    fn a_shell_result_becomes_a_check_whose_badge_reads_the_exit() {
        let mut app = app();
        shell_check(&mut app, 0, "test result: ok. 10 passed");
        assert_eq!(app.checks().len(), 1);
        assert_eq!(app.checks()[0].badge(app.edit_serial()), "exited 0");
        let detail = app.checks()[0].detail_lines(app.edit_serial()).join("\n");
        assert!(detail.contains("not counted"), "{detail}");

        shell_check(&mut app, 1, "FAILED");
        assert_eq!(app.checks()[1].badge(app.edit_serial()), "failed 1");
        let detail = app.checks()[1].detail_lines(app.edit_serial()).join("\n");
        assert!(!detail.contains("exited 0"), "{detail}");
    }

    fn app_at(root: &Path) -> App {
        App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: Mode::Manual,
            cwd: root.to_path_buf(),
        })
    }

    fn last_notice(app: &App) -> String {
        app.transcript
            .rows()
            .iter()
            .rev()
            .find(|row| row.kind == RowKind::Notice)
            .map(|row| row.text.clone())
            .unwrap_or_default()
    }

    #[test]
    fn the_exit_record_keeps_the_conversation_and_drops_notices() {
        let mut app = app();
        assert_eq!(
            app.exit_record(80, 100),
            None,
            "nothing said, nothing printed"
        );
        app.transcript.push_notice("trust warning");
        assert_eq!(
            app.exit_record(80, 100),
            None,
            "a notice alone is not a conversation"
        );

        app.transcript.push_user("fix the login redirect");
        app.apply(AgentEvent::ToolStart {
            name: "read_file".to_owned(),
            arguments: r#"{"file_path":"auth.py"}"#.to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "read_file".to_owned(),
            output: "line one\nline two".to_owned(),
            is_error: false,
            execution: None,
        });
        app.apply(AgentEvent::Text(
            "Patched auth.py so the query string survives.".to_owned(),
        ));
        let record = app.exit_record(80, 100).expect("a record");
        let lines: Vec<&str> = record.lines().collect();
        assert!(lines[0].ends_with("fix the login redirect"), "{record}");
        assert!(
            lines.iter().any(|line| line.contains("read_file")),
            "{record}"
        );
        assert!(
            lines
                .iter()
                .any(|line| line.contains("line one") && !line.contains("line two")),
            "a tool result is one line: {record}"
        );
        assert!(record.contains("Patched auth.py"), "{record}");
        assert!(!record.contains("trust warning"), "{record}");
        assert!(
            lines
                .iter()
                .all(|line| niki_render::display_width(line) <= 80)
        );

        let short = app.exit_record(80, 2).expect("a record");
        assert!(short.starts_with("… "), "{short}");
        assert_eq!(short.lines().count(), 3);
    }

    #[test]
    fn takes_explains_itself_and_refuses_what_it_cannot_do() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = app_at(&root);

        app.slash("/takes");
        assert!(last_notice(&app).starts_with("usage: /takes [2|3] <prompt>"));
        app.slash("/takes diff 1");
        assert!(last_notice(&app).starts_with("there are no takes"));
        app.slash("/takes keep 1");
        assert!(last_notice(&app).starts_with("there are no takes"));
        app.slash("/takes drop");
        assert_eq!(last_notice(&app), "there are no takes to drop");
        app.slash("/takes 5 fix it");
        assert_eq!(last_notice(&app), "takes run 2 or 3 attempts, not 5");
        app.slash("/takes fix it");
        assert_eq!(last_notice(&app), "takes are not available in this build");

        app.set_take_runner(crate::takes::TakeRunner {
            program: PathBuf::from("niki"),
            config: None,
            allow: None,
            sandbox: None,
            env: Vec::new(),
        });
        app.slash("/takes fix it");
        assert!(
            last_notice(&app).contains("need a git repository"),
            "{}",
            last_notice(&app)
        );
        assert!(!app.takes_running());
    }

    #[test]
    fn undo_puts_back_the_newest_editing_turn_and_tells_the_model() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = app_at(&root);
        let edited = root.join("a.rs");
        let created = root.join("new.rs");

        // An older turn's write is replaced by the newer turn's.
        let _ = app.begin_turn("first".to_owned(), Vec::new());
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            &root.join("old.rs"),
            Some(b"o"),
            Some(b"p"),
        )));
        app.status.turn = TurnState::Idle;
        let _ = app.begin_turn("change things".to_owned(), Vec::new());
        std::fs::write(&edited, "middle").expect("write");
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            &edited,
            Some(b"before"),
            Some(b"middle"),
        )));
        std::fs::write(&edited, "after").expect("write");
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            &edited,
            Some(b"middle"),
            Some(b"after"),
        )));
        std::fs::write(&created, "made").expect("write");
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            &created,
            None,
            Some(b"made"),
        )));
        app.status.turn = TurnState::Idle;

        assert_eq!(app.slash("/undo"), None);
        assert_eq!(std::fs::read_to_string(&edited).expect("read"), "before");
        assert!(!created.exists(), "a file the turn created is removed");
        let notice = last_notice(&app);
        assert!(notice.contains("a.rs restored"), "{notice}");
        assert!(notice.contains("new.rs removed"), "{notice}");
        assert!(!notice.contains("old.rs"), "only the newest turn: {notice}");

        match app.begin_turn("next".to_owned(), Vec::new()) {
            Command::Submit(text) => {
                assert!(text.starts_with("[The person undid"), "{text}");
                assert!(text.contains("a.rs restored"), "{text}");
                assert!(text.ends_with("\n\nnext"), "{text}");
            }
            other => panic!("expected a prompt, got {other:?}"),
        }
        let shown = app
            .transcript
            .rows()
            .iter()
            .rev()
            .find(|row| row.kind == RowKind::User)
            .map(|row| row.text.clone());
        assert_eq!(
            shown.as_deref(),
            Some("next"),
            "the row keeps what was typed"
        );

        app.status.turn = TurnState::Idle;
        app.slash("/undo");
        assert!(last_notice(&app).starts_with("nothing to undo"));
    }

    #[test]
    fn undo_leaves_a_file_that_changed_since_alone() {
        let temp = tempfile::tempdir().expect("temp");
        let root = temp.path().canonicalize().expect("root");
        let mut app = app_at(&root);
        let path = root.join("a.rs");
        let _ = app.begin_turn("edit".to_owned(), Vec::new());
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            &path,
            Some(b"before"),
            Some(b"after"),
        )));
        app.status.turn = TurnState::Idle;
        std::fs::write(&path, "the person's own edit").expect("write");

        app.slash("/undo");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "the person's own edit"
        );
        let notice = last_notice(&app);
        assert!(
            notice.contains("left alone: a.rs (changed after"),
            "{notice}"
        );
        match app.begin_turn("next".to_owned(), Vec::new()) {
            Command::Submit(text) => assert_eq!(text, "next", "nothing was undone"),
            other => panic!("expected a prompt, got {other:?}"),
        }
    }

    #[test]
    fn a_later_edit_marks_the_check_stale_without_deleting_it() {
        let mut app = app();
        shell_check(&mut app, 0, "ok");
        app.apply(AgentEvent::Mutation(niki_tools::FileMutation::new(
            Path::new("/work/a.rs"),
            Some(b"before"),
            Some(b"after"),
        )));
        assert_eq!(app.edit_serial(), 1);
        assert_eq!(app.checks().len(), 1);
        assert_eq!(app.checks()[0].badge(1), "exited 0 stale");
        assert!(
            app.checks()[0]
                .detail_lines(1)
                .join("\n")
                .contains("stale: a file changed")
        );
    }

    #[test]
    fn a_shell_error_keeps_the_command_it_never_ran() {
        let mut app = app();
        app.apply(AgentEvent::ToolStart {
            name: "shell".to_owned(),
            arguments: r#"{"command":"make test","cwd":"work"}"#.to_owned(),
        });
        app.apply(AgentEvent::ToolEnd {
            name: "shell".to_owned(),
            output: "refused: manual approval".to_owned(),
            is_error: true,
            execution: None,
        });
        assert_eq!(app.checks().len(), 1);
        let check = &app.checks()[0];
        assert_eq!(check.badge(0), "error");
        let detail = check.detail_lines(0).join("\n");
        assert!(detail.contains("make test"), "{detail}");
        assert!(detail.contains("no process exit was reported"), "{detail}");
    }

    #[test]
    fn f11_opens_checks_and_f9_attaches_the_selected_one() {
        let mut app = app();
        shell_check(&mut app, 0, "ok");
        shell_check(&mut app, 1, "FAILED");
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::F(11), KeyModifiers::NONE)),
            None
        );
        assert!(app.workspace_open());
        assert_eq!(app.workspace().inspector, Inspector::Checks);
        assert_eq!(app.workspace().focus, Pane::Inspector);
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE)),
            None
        );
        assert_eq!(app.workspace().check_selected, 1);
        assert_eq!(
            app.handle_key(KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE)),
            None
        );
        assert!(
            app.composer
                .text()
                .starts_with("[check failed 1: cargo test in /work]"),
            "{}",
            app.composer.text()
        );
    }

    #[test]
    fn a_new_session_drops_the_checks_and_their_serial() {
        let mut app = app();
        shell_check(&mut app, 0, "ok");
        app.new_session();
        assert!(app.checks().is_empty());
        assert_eq!(app.edit_serial(), 0);
        assert_eq!(app.next_check_id, 0);
    }

    #[test]
    fn resuming_a_turn_that_stopped_mid_call_says_the_outcome_is_unknown() {
        let temp = tempfile::tempdir().expect("tempdir");
        let mut app = app();
        let sessions = store(&temp);
        let session = sessions.create("/work").expect("session");
        sessions
            .append_event(&session, 1, "turn_start", None, None, "{}")
            .expect("start");
        sessions
            .append_event(&session, 1, "tool_start", Some("1.1"), Some("shell"), "{}")
            .expect("call");
        app.attach_sessions(sessions);

        type_text(&mut app, &format!("/resume {}", session.as_str()));
        assert_eq!(
            press(&mut app, KeyCode::Enter),
            Some(Command::LoadHistory(Vec::new()))
        );
        let rows = app.transcript.rows();
        assert!(
            rows.iter()
                .any(|row| row.text.contains("outcome is unknown") && row.text.contains("shell")),
            "{rows:?}"
        );
        assert!(
            rows.iter()
                .any(|row| row.text.contains("left after turn 1")),
            "{rows:?}"
        );
    }

    fn config_app(path: &std::path::Path) -> App {
        let mut app = app();
        app.set_config(
            Config::from_str("").expect("empty config"),
            path.to_path_buf(),
        );
        app
    }

    #[test]
    fn a_setting_write_keeps_the_comment_and_the_next_write_uses_the_new_bytes() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\" # my choice\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        // Enter on the theme row stages the next palette; nothing is written.
        press(&mut app, KeyCode::Enter);
        let staged = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.state().theme.clone(),
            other => panic!("settings open: {other:?}"),
        };
        let preview = std::fs::read_to_string(&path).expect("read");
        assert!(
            preview.contains("theme = \"niki\""),
            "preview writes nothing: {preview}"
        );
        press_ctrl(&mut app, 's');
        let first = std::fs::read_to_string(&path).expect("read");
        assert!(
            first.contains(&format!("theme = \"{staged}\" # my choice")),
            "{first}"
        );
        let (text, error) = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.status().expect("an inline save result"),
            other => panic!("settings open: {other:?}"),
        };
        assert!(!error, "the inline result reads as a success");
        assert!(text.contains("saved to"), "{text}");
        // The saved row is no longer staged; stage and save motion.
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Enter);
        press_ctrl(&mut app, 's');
        let second = std::fs::read_to_string(&path).expect("read");
        assert!(
            second.contains(&format!("theme = \"{staged}\"")),
            "the first write survived"
        );
        assert!(second.contains("motion = \"reduced\""), "{second}");
    }

    #[test]
    fn an_external_config_change_is_not_overwritten() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\"\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        std::fs::write(&path, "[ui]\ntheme = \"high-contrast\"\n").expect("external edit");
        press_ctrl(&mut app, 's');
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(
            text.contains("high-contrast"),
            "the other edit stands: {text}"
        );
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("changed on disk"), "{}", last.text);
        let (text, error) = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.status().expect("an inline save result"),
            other => panic!("settings open: {other:?}"),
        };
        assert!(error, "the inline result reads as a failure");
        assert!(text.contains("changed on disk"), "{text}");
    }

    #[test]
    fn a_conflict_reloads_on_r_and_the_retry_keeps_the_external_edit() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\" # mine\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        let staged = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.state().theme.clone(),
            other => panic!("settings open: {other:?}"),
        };
        std::fs::write(
            &path,
            "[ui]\ntheme = \"niki\" # mine\nmotion = \"reduced\"\n",
        )
        .expect("external edit");
        press_ctrl(&mut app, 's');
        press(&mut app, KeyCode::Char('r'));
        let (text, error) = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.status().expect("reload result"),
            other => panic!("settings open: {other:?}"),
        };
        assert!(!error, "{text}");
        assert!(text.contains("reloaded"), "{text}");
        press_ctrl(&mut app, 's');
        let saved = std::fs::read_to_string(&path).expect("read");
        assert!(
            saved.contains(&format!("theme = \"{staged}\" # mine")),
            "{saved}"
        );
        assert!(saved.contains("motion = \"reduced\""), "{saved}");
    }

    #[test]
    fn a_conflict_overwrites_on_o_and_preserves_unrelated_keys() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\"\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        let staged = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.state().theme.clone(),
            other => panic!("settings open: {other:?}"),
        };
        std::fs::write(&path, "[ui]\ntheme = \"niki\"\nprogress = false\n").expect("external edit");
        press_ctrl(&mut app, 's');
        press(&mut app, KeyCode::Char('o'));
        let saved = std::fs::read_to_string(&path).expect("read");
        assert!(saved.contains(&format!("theme = \"{staged}\"")), "{saved}");
        assert!(saved.contains("progress = false"), "{saved}");
    }

    #[test]
    fn escape_dismisses_a_conflict_and_keeps_the_file() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\"\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        std::fs::write(&path, "[ui]\ntheme = \"high-contrast\"\n").expect("external edit");
        press_ctrl(&mut app, 's');
        press(&mut app, KeyCode::Esc);
        let modal = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal,
            other => panic!("settings stays open: {other:?}"),
        };
        assert!(!modal.conflict());
        assert!(modal.status().is_none());
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("high-contrast"), "{text}");
    }

    #[test]
    fn the_settings_page_has_categories_and_a_keys_view() {
        let mut app = app();
        app.open_settings();
        press(&mut app, KeyCode::Tab);
        let effects = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.rows().len(),
            other => panic!("settings open: {other:?}"),
        };
        assert_eq!(effects, 4, "effects owns four rows");
        press(&mut app, KeyCode::Tab);
        let keys = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.key_rows(),
            other => panic!("settings open: {other:?}"),
        };
        assert!(
            keys.iter()
                .any(|(action, chord)| action == "workspace" && chord == "f5"),
            "{keys:?}"
        );
        type_text(&mut app, "pin");
        let filtered = match app.modal.as_ref() {
            Some(Modal::Settings(modal)) => modal.key_rows(),
            other => panic!("settings open: {other:?}"),
        };
        assert!(
            filtered.iter().all(|(action, _)| action == "pin"),
            "{filtered:?}"
        );
    }

    #[test]
    fn a_discarded_preview_leaves_the_file_and_the_screen_alone() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"niki\"\n").expect("fixture");
        let mut app = config_app(&path);
        let before = app.palette.name;
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        assert_ne!(app.palette.name, before, "the preview is visible");
        press_ctrl(&mut app, 'z');
        assert_eq!(app.palette.name, before, "Ctrl+Z restores the screen");
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("theme = \"niki\""), "nothing was written");
        // The list stays open with no staged rows.
        let Some(Modal::Settings(modal)) = app.modal.as_ref() else {
            panic!("the settings screen is still open");
        };
        assert!(!modal.is_dirty());
    }

    #[test]
    fn the_settings_rows_name_the_source_of_each_value() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::write(&path, "[ui]\ntheme = \"mono\"\n[keys]\n").expect("fixture");
        let mut app = config_app(&path);
        app.open_settings();
        let Some(Modal::Settings(modal)) = app.modal.as_ref() else {
            panic!("settings opened");
        };
        assert_eq!(modal.source("theme"), "config");
        assert_eq!(modal.source("welcome"), "default");
        assert!(modal.timing("theme").contains("saved for the next launch"));
    }

    #[test]
    fn an_unreadable_config_is_not_replaced() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("config.toml");
        std::fs::create_dir(&path).expect("a directory in the file's place");
        let mut app = config_app(&path);
        app.open_settings();
        press(&mut app, KeyCode::Enter);
        press_ctrl(&mut app, 's');
        assert!(path.is_dir(), "the unreadable path was left alone");
        let last = app.transcript.rows().last().expect("an error");
        assert!(last.text.contains("could not read"), "{}", last.text);
    }

    #[test]
    fn a_preview_enters_the_draft_only_when_asked() {
        let mut app = app();
        app.previewed(Ok(niki_preview::Capture {
            protocol: niki_preview::PROTOCOL_VERSION,
            capture_id: "c1".to_owned(),
            title: "Example".to_owned(),
            url: "http://127.0.0.1:3000/".to_owned(),
            viewport: niki_preview::Viewport {
                width: 1280,
                height: 800,
            },
            captured_at_ms: 1,
            headings: vec!["Workspace preview".to_owned()],
            controls: vec![niki_preview::Control {
                tag: "button".to_owned(),
                role: "button".to_owned(),
                name: "Run the suite".to_owned(),
            }],
            text: "Workspace preview Run the suite".to_owned(),
            console_errors: vec!["boom".to_owned()],
            browser: "Chrome/1".to_owned(),
        }));
        assert!(
            app.composer.text().is_empty(),
            "a capture alone must not edit the draft"
        );
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("preview: Example"), "{}", last.text);

        app.attach_preview();
        let draft = app.composer.text();
        assert!(
            draft.contains("Page Example — http://127.0.0.1:3000/"),
            "{draft}"
        );
        assert!(draft.contains("button \"Run the suite\""), "{draft}");
        assert!(draft.contains("Console errors: 1"), "{draft}");
    }

    #[test]
    fn a_preview_failure_is_one_error_row() {
        let mut app = app();
        app.previewed(Err("no browser".to_owned()));
        let last = app.transcript.rows().last().expect("an error");
        assert!(
            last.text.contains("preview failed: no browser"),
            "{}",
            last.text
        );
        assert_eq!(app.status.turn, TurnState::Idle);
    }

    /// A header-only PNG: enough for the size and magic checks, not a picture.
    fn fake_png(width: u32, height: u32, marker: u8) -> Vec<u8> {
        let mut png = vec![0u8; 32];
        png[..8].copy_from_slice(b"\x89PNG\r\n\x1a\n");
        png[12..16].copy_from_slice(b"IHDR");
        png[16..20].copy_from_slice(&width.to_be_bytes());
        png[20..24].copy_from_slice(&height.to_be_bytes());
        png[24] = marker;
        png
    }

    fn fake_shot(id: &str, width: u32, height: u32, marker: u8) -> niki_preview::Screenshot {
        niki_preview::Screenshot {
            protocol: niki_preview::PROTOCOL_VERSION,
            capture_id: id.to_owned(),
            url: "http://127.0.0.1:3000/".to_owned(),
            viewport: niki_preview::Viewport {
                width: 1280,
                height: 800,
            },
            captured_at_ms: 1,
            width,
            height,
            area: niki_preview::Area::Viewport,
            browser: "Chrome/1".to_owned(),
            png: fake_png(width, height, marker),
        }
    }

    #[test]
    fn a_screenshot_enters_the_draft_only_when_asked() {
        let mut app = app();
        app.previewed_screenshot(Ok(fake_shot("s1", 100, 40, 1)));
        assert!(
            app.composer.text().is_empty(),
            "a shot alone must not edit the draft"
        );
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("preview shot: 100x40"), "{}", last.text);

        app.attach_screenshot();
        let draft = app.composer.text();
        assert!(draft.contains("[image #1: preview-s1.png]"), "{draft}");
        assert_eq!(app.images.len(), 1);
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("endpoint decides"), "{}", last.text);
    }

    #[test]
    fn a_stale_screenshot_is_labelled_when_attached() {
        let mut app = app();
        app.previewed_screenshot(Ok(fake_shot("s1", 100, 40, 1)));
        app.edit_serial = 7;
        app.attach_screenshot();
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("stale"), "{}", last.text);
        assert_eq!(app.images.len(), 1, "stale still attaches when asked");
    }

    #[test]
    fn two_shots_compare_by_size_and_bytes_only() {
        let mut app = app();
        app.previewed_screenshot(Ok(fake_shot("s1", 100, 40, 1)));
        app.previewed_screenshot(Ok(fake_shot("s2", 100, 40, 1)));
        app.compare_screenshots();
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("identical"), "{}", last.text);

        app.previewed_screenshot(Ok(fake_shot("s3", 100, 40, 2)));
        app.compare_screenshots();
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("differ"), "{}", last.text);
        assert!(
            last.text.contains("cause is not identified"),
            "{}",
            last.text
        );

        app.previewed_screenshot(Ok(fake_shot("s4", 100, 60, 2)));
        app.compare_screenshots();
        let last = app.transcript.rows().last().expect("a notice");
        assert!(last.text.contains("unmatched"), "{}", last.text);
        assert!(last.text.contains("100x40"), "{}", last.text);
        assert!(last.text.contains("100x60"), "{}", last.text);

        assert!(
            app.composer.text().is_empty(),
            "comparing never edits the draft"
        );
        assert!(app.images.is_empty(), "comparing never attaches an image");
    }

    #[test]
    fn the_preview_shot_command_parses_a_url_and_selector() {
        let mut app = app();
        assert_eq!(
            app.slash("/preview shot http://127.0.0.1:3000 --selector #box"),
            Some(Command::Screenshot {
                url: "http://127.0.0.1:3000".to_owned(),
                selector: Some("#box".to_owned()),
            })
        );
        assert_eq!(app.status.turn, TurnState::Working);
        assert_eq!(
            app.slash("/preview shot http://127.0.0.1:3000/"),
            Some(Command::Screenshot {
                url: "http://127.0.0.1:3000/".to_owned(),
                selector: None,
            })
        );
        assert_eq!(app.slash("/preview shot"), None);
    }
}
