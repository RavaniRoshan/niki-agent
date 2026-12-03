//! The `[ui]` settings, changed from the app instead of the file.
//!
//! Every row is one key in the configuration's `[ui]` table. Typing filters
//! the rows through the shared fuzzy matcher. `Enter` or space previews the
//! next value on the running screen; nothing is written yet. `Ctrl+S` commits
//! every staged change to the file and to the next launch; `Ctrl+Z` undoes the
//! staged changes; `Esc` undoes them and closes. The footer and the detail line
//! say which of those a row is in, so a preview never reads as a saved value.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::Outcome;

/// One value the settings screen changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setting {
    /// A palette name from the theme registry.
    Theme(String),
    /// `full` or `reduced`.
    Motion(String),
    /// `unicode` or `ascii`.
    Glyphs(String),
    /// Draw the welcome block on the first screen.
    Welcome(bool),
    /// Draw the spinner beside the turn state.
    Progress(bool),
    /// Animate the activity marker on a running tool call.
    Shimmer(bool),
    /// Set the terminal window title.
    Title(bool),
}

impl Setting {
    /// The `[ui]` key this value is written to.
    #[must_use]
    pub fn key(&self) -> &'static str {
        match self {
            Self::Theme(_) => "theme",
            Self::Motion(_) => "motion",
            Self::Glyphs(_) => "glyphs",
            Self::Welcome(_) => "welcome",
            Self::Progress(_) => "progress",
            Self::Shimmer(_) => "shimmer",
            Self::Title(_) => "title",
        }
    }

    /// The value as a TOML literal, ready for the configuration file.
    #[must_use]
    pub fn toml(&self) -> String {
        match self {
            Self::Theme(name) | Self::Motion(name) | Self::Glyphs(name) => format!("\"{name}\""),
            Self::Welcome(on) | Self::Progress(on) | Self::Shimmer(on) | Self::Title(on) => {
                on.to_string()
            }
        }
    }
}

/// The values the screen starts from, gathered from the running app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsState {
    /// Palette in use.
    pub theme: String,
    /// `full` or `reduced`.
    pub motion: String,
    /// `unicode` or `ascii`.
    pub glyphs: String,
    /// Welcome block.
    pub welcome: bool,
    /// Spinner.
    pub progress: bool,
    /// Activity shimmer.
    pub shimmer: bool,
    /// Window title.
    pub title: bool,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            theme: "niki".to_owned(),
            motion: "full".to_owned(),
            glyphs: "unicode".to_owned(),
            welcome: true,
            progress: true,
            shimmer: true,
            title: true,
        }
    }
}

/// One group of the settings page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    /// Palette, motion and glyphs.
    Appearance,
    /// Welcome block, spinner, shimmer and title.
    Effects,
    /// The effective key bindings, read-only.
    Keys,
}

impl Category {
    /// Every category, in rail order.
    pub const ALL: [Self; 3] = [Self::Appearance, Self::Effects, Self::Keys];

    /// The rail label.
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Self::Appearance => "appearance",
            Self::Effects => "effects",
            Self::Keys => "keys",
        }
    }

    /// The `[ui]` rows this category owns, in drawing order.
    #[must_use]
    pub fn labels(self) -> &'static [&'static str] {
        match self {
            Self::Appearance => &["theme", "motion", "glyphs"],
            Self::Effects => &["welcome", "progress", "shimmer", "title"],
            Self::Keys => &[],
        }
    }

    fn next(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|category| *category == self)
            .unwrap_or(0);
        Self::ALL[(index + 1) % Self::ALL.len()]
    }

    fn previous(self) -> Self {
        let index = Self::ALL
            .iter()
            .position(|category| *category == self)
            .unwrap_or(0);
        Self::ALL[(index + Self::ALL.len() - 1) % Self::ALL.len()]
    }
}

/// The keymap as the settings page shows it: one row per binding, plus the
/// configuration error when `[keys]` no longer validates.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KeyReport {
    rows: Vec<(String, String)>,
    error: Option<String>,
}

/// The settings list: a moving highlight, a search, staged changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsModal {
    state: SettingsState,
    original: SettingsState,
    themes: Vec<String>,
    selected: usize,
    query: String,
    sources: Option<Box<[Option<&'static str>; 7]>>,
    status: Option<Box<(bool, String)>>,
    category: Category,
    keys: Option<Box<KeyReport>>,
    conflict: bool,
}

/// The rows, in drawing order.
const LABELS: [&str; 7] = [
    "theme", "motion", "glyphs", "welcome", "progress", "shimmer", "title",
];

impl SettingsModal {
    /// Open the list on `state`, cycling `themes` in the order given.
    #[must_use]
    pub fn new(state: SettingsState, themes: Vec<String>) -> Self {
        Self {
            original: state.clone(),
            state,
            themes,
            selected: 0,
            query: String::new(),
            sources: None,
            status: None,
            category: Category::Appearance,
            keys: None,
            conflict: false,
        }
    }

    /// Attach the effective key bindings and any `[keys]` error.
    #[must_use]
    pub fn with_keys(mut self, rows: Vec<(String, String)>, error: Option<String>) -> Self {
        self.keys = Some(Box::new(KeyReport { rows, error }));
        self
    }

    /// The group the page is showing.
    #[must_use]
    pub fn category(&self) -> Category {
        self.category
    }

    /// The keymap rows the search leaves, best first.
    #[must_use]
    pub fn key_rows(&self) -> Vec<(String, String)> {
        let Some(keys) = &self.keys else {
            return Vec::new();
        };
        niki_fuzzy::rank(&self.query, &keys.rows, |row| row.0.as_str())
            .into_iter()
            .map(|(row, _)| row.clone())
            .collect()
    }

    /// Why `[keys]` no longer validates, when it does not.
    #[must_use]
    pub fn key_error(&self) -> Option<&str> {
        self.keys.as_ref().and_then(|keys| keys.error.as_deref())
    }

    /// Whether the last save was refused because the file changed.
    #[must_use]
    pub fn conflict(&self) -> bool {
        self.conflict
    }

    /// Mark that the next key chooses how to resolve a refused save.
    pub fn set_conflict(&mut self) {
        self.conflict = true;
    }

    /// Stop asking; the staged values stay on screen.
    pub fn clear_conflict(&mut self) {
        self.conflict = false;
        self.status = None;
    }

    /// Attach where each label's effective value came from, in `LABELS` order.
    ///
    /// `Some("config")` and `Some("environment")` mark an inherited value;
    /// `None` is the built-in default.
    #[must_use]
    pub fn with_sources(mut self, sources: [Option<&'static str>; 7]) -> Self {
        self.sources = Some(Box::new(sources));
        self
    }

    /// The values the list currently shows, including staged changes.
    #[must_use]
    pub fn state(&self) -> &SettingsState {
        &self.state
    }

    /// Which row the highlight is on, counted within the filtered list.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The search text, for the screen to show above the rows.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Whether any row holds a staged change that has not been applied.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        self.state != self.original
    }

    /// The staged changes, in `LABELS` order.
    #[must_use]
    pub fn changed(&self) -> Vec<Setting> {
        diff(&self.original, &self.state)
    }

    /// Record that the file now holds every staged value.
    pub fn mark_applied(&mut self) {
        self.original = self.state.clone();
    }

    /// Record that the file now holds one value; other staged rows stay dirty.
    pub fn mark_saved(&mut self, setting: &Setting) {
        set_field(&mut self.original, setting);
    }

    /// The last save result, beside the rows: `(text, is_error)`.
    #[must_use]
    pub fn status(&self) -> Option<(&str, bool)> {
        self.status
            .as_deref()
            .map(|(error, text)| (text.as_str(), *error))
    }

    /// Put a save result beside the rows until the next change.
    pub fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Box::new((error, text.into())));
    }

    /// Drop the last save result, which a new preview or undo makes stale.
    pub fn clear_status(&mut self) {
        self.status = None;
    }

    /// Where one row's effective value came from.
    #[must_use]
    pub fn source(&self, label: &str) -> &'static str {
        LABELS
            .iter()
            .position(|candidate| *candidate == label)
            .and_then(|index| {
                self.sources
                    .as_ref()
                    .and_then(|sources| sources.get(index))
                    .copied()
                    .flatten()
            })
            .unwrap_or("default")
    }

    /// When one row's value applies and whether a save is still needed.
    #[must_use]
    pub fn timing(&self, label: &str) -> &'static str {
        if self.source(label) == "environment" {
            "applies now; this launch is environment-owned"
        } else if self.is_changed(label) {
            "preview only; Ctrl+S saves it for the next launch"
        } else {
            "applies now; saved for the next launch"
        }
    }

    /// Whether one row's value differs from the value it opened with.
    #[must_use]
    pub fn is_changed(&self, label: &str) -> bool {
        self.changed().iter().any(|setting| setting.key() == label)
    }

    /// The labels in this category that match the search, best first.
    fn visible(&self) -> Vec<&'static str> {
        let labels = self.category.labels();
        niki_fuzzy::rank(&self.query, labels, |label| label)
            .into_iter()
            .map(|(label, _)| *label)
            .collect()
    }

    /// The value one label holds.
    fn value(&self, label: &str) -> String {
        let on_off = |value: bool| if value { "on" } else { "off" }.to_owned();
        match label {
            "theme" => self.state.theme.clone(),
            "motion" => self.state.motion.clone(),
            "glyphs" => self.state.glyphs.clone(),
            "welcome" => on_off(self.state.welcome),
            "progress" => on_off(self.state.progress),
            "shimmer" => on_off(self.state.shimmer),
            _ => on_off(self.state.title),
        }
    }

    /// Every row the search leaves: its key and the value it holds.
    #[must_use]
    pub fn rows(&self) -> Vec<(&'static str, String)> {
        self.visible()
            .into_iter()
            .map(|label| (label, self.value(label)))
            .collect()
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        let control = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.conflict {
            return match key.code {
                KeyCode::Char('r') if !control => {
                    self.clear_conflict();
                    Outcome::ReloadConfig
                }
                KeyCode::Char('o') if !control => {
                    self.clear_conflict();
                    Outcome::OverwriteConfig
                }
                KeyCode::Esc => {
                    self.clear_conflict();
                    Outcome::Stay
                }
                _ => Outcome::Stay,
            };
        }
        match key.code {
            KeyCode::Tab | KeyCode::BackTab => {
                self.category = if key.code == KeyCode::Tab {
                    self.category.next()
                } else {
                    self.category.previous()
                };
                self.selected = 0;
                self.query.clear();
                self.status = None;
                Outcome::Stay
            }
            KeyCode::Char('s') if control => {
                if self.category == Category::Keys {
                    return Outcome::Stay;
                }
                let changed = self.changed();
                if changed.is_empty() {
                    Outcome::Stay
                } else {
                    Outcome::Apply(changed)
                }
            }
            KeyCode::Char('z') if control => {
                self.state = self.original.clone();
                self.status = None;
                Outcome::Sync
            }
            KeyCode::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.selected = 0;
                    Outcome::Stay
                } else if self.category != Category::Appearance {
                    self.category = self.category.previous();
                    self.selected = 0;
                    self.status = None;
                    Outcome::Stay
                } else {
                    self.state = self.original.clone();
                    Outcome::Close
                }
            }
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Outcome::Stay
            }
            KeyCode::Down => {
                let len = self.row_count();
                if len > 0 {
                    self.selected = (self.selected + 1).min(len - 1);
                }
                Outcome::Stay
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                Outcome::Stay
            }
            KeyCode::Enter | KeyCode::Char(' ') | KeyCode::Right
                if self.category != Category::Keys =>
            {
                self.cycle();
                Outcome::Sync
            }
            KeyCode::Left if self.category != Category::Keys => {
                self.cycle_back();
                Outcome::Sync
            }
            KeyCode::Char(character) if !control => {
                self.query.push(character);
                self.selected = 0;
                Outcome::Stay
            }
            _ => Outcome::Stay,
        }
    }

    /// How many rows the current category and search leave.
    fn row_count(&self) -> usize {
        if self.category == Category::Keys {
            self.key_rows().len()
        } else {
            self.visible().len()
        }
    }

    /// The next value for the selected row, when the search left one.
    fn cycle(&mut self) {
        let Some(label) = self.visible().get(self.selected).copied() else {
            return;
        };
        self.status = None;
        match label {
            "theme" => {
                let theme = next_in(&self.themes, &self.state.theme);
                self.state.theme.clone_from(&theme);
            }
            "motion" => {
                let motion = flip(&self.state.motion, "full", "reduced");
                self.state.motion.clone_from(&motion);
            }
            "glyphs" => {
                let glyphs = flip(&self.state.glyphs, "unicode", "ascii");
                self.state.glyphs.clone_from(&glyphs);
            }
            "welcome" => self.state.welcome = !self.state.welcome,
            "progress" => self.state.progress = !self.state.progress,
            "shimmer" => self.state.shimmer = !self.state.shimmer,
            _ => self.state.title = !self.state.title,
        }
    }

    /// The previous value for the selected row, which is the same toggle for
    /// everything but the theme list.
    fn cycle_back(&mut self) {
        let Some(label) = self.visible().get(self.selected).copied() else {
            return;
        };
        self.status = None;
        if label == "theme" {
            let index = self
                .themes
                .iter()
                .position(|name| *name == self.state.theme)
                .unwrap_or(0);
            let index = (index + self.themes.len().saturating_sub(1)) % self.themes.len().max(1);
            let theme = self.themes.get(index).cloned().unwrap_or_default();
            self.state.theme.clone_from(&theme);
        } else {
            self.cycle();
        }
    }
}

/// Every field that differs between two states.
fn diff(from: &SettingsState, to: &SettingsState) -> Vec<Setting> {
    let mut changed = Vec::new();
    if from.theme != to.theme {
        changed.push(Setting::Theme(to.theme.clone()));
    }
    if from.motion != to.motion {
        changed.push(Setting::Motion(to.motion.clone()));
    }
    if from.glyphs != to.glyphs {
        changed.push(Setting::Glyphs(to.glyphs.clone()));
    }
    if from.welcome != to.welcome {
        changed.push(Setting::Welcome(to.welcome));
    }
    if from.progress != to.progress {
        changed.push(Setting::Progress(to.progress));
    }
    if from.shimmer != to.shimmer {
        changed.push(Setting::Shimmer(to.shimmer));
    }
    if from.title != to.title {
        changed.push(Setting::Title(to.title));
    }
    changed
}

/// Copy one value into a state.
fn set_field(state: &mut SettingsState, setting: &Setting) {
    match setting {
        Setting::Theme(value) => state.theme.clone_from(value),
        Setting::Motion(value) => state.motion.clone_from(value),
        Setting::Glyphs(value) => state.glyphs.clone_from(value),
        Setting::Welcome(on) => state.welcome = *on,
        Setting::Progress(on) => state.progress = *on,
        Setting::Shimmer(on) => state.shimmer = *on,
        Setting::Title(on) => state.title = *on,
    }
}

/// The name after `current`, wrapping at the end.
fn next_in(names: &[String], current: &str) -> String {
    let index = names.iter().position(|name| name == current).unwrap_or(0);
    names
        .get((index + 1) % names.len().max(1))
        .cloned()
        .unwrap_or_default()
}

/// The other of two names.
fn flip(current: &str, first: &str, second: &str) -> String {
    if current == first {
        second.to_owned()
    } else {
        first.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn modal() -> SettingsModal {
        SettingsModal::new(
            SettingsState::default(),
            vec!["niki".to_owned(), "mono".to_owned()],
        )
    }

    fn press(modal: &mut SettingsModal, code: KeyCode) -> Outcome {
        modal.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    fn press_ctrl(modal: &mut SettingsModal, character: char) -> Outcome {
        modal.handle_key(KeyEvent::new(
            KeyCode::Char(character),
            KeyModifiers::CONTROL,
        ))
    }

    #[test]
    fn enter_stages_a_switch_without_saving_it() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Tab);
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert!(!modal.state().welcome);
        assert!(modal.is_dirty());
        assert_eq!(
            modal.changed(),
            vec![Setting::Welcome(false)],
            "one staged change"
        );
        assert_eq!(modal.rows()[0].1, "off");
    }

    #[test]
    fn the_theme_row_cycles_through_the_names_it_was_given() {
        let mut modal = modal();
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert_eq!(modal.state().theme, "mono");
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert_eq!(modal.state().theme, "niki");
        assert!(!modal.is_dirty(), "a full cycle returns to the start");
    }

    #[test]
    fn motion_and_glyphs_swap_between_their_two_values() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Down);
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert_eq!(modal.state().motion, "reduced");
        press(&mut modal, KeyCode::Down);
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert_eq!(modal.state().glyphs, "ascii");
    }

    #[test]
    fn ctrl_s_applies_only_the_changed_keys() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Enter); // theme -> mono
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Enter); // glyphs -> ascii
        assert_eq!(
            press_ctrl(&mut modal, 's'),
            Outcome::Apply(vec![
                Setting::Theme("mono".to_owned()),
                Setting::Glyphs("ascii".to_owned())
            ])
        );
        assert!(modal.is_dirty(), "the app has not reported the write yet");
        modal.mark_applied();
        assert!(!modal.is_dirty());
        assert_eq!(press_ctrl(&mut modal, 's'), Outcome::Stay);
    }

    #[test]
    fn mark_saved_clears_one_row_and_leaves_the_rest_staged() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Enter); // theme
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Enter); // glyphs
        modal.mark_saved(&Setting::Theme("mono".to_owned()));
        assert!(modal.is_dirty());
        assert_eq!(modal.changed(), vec![Setting::Glyphs("ascii".to_owned())]);
    }

    #[test]
    fn ctrl_z_restores_every_staged_value() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Enter);
        press(&mut modal, KeyCode::Down);
        press(&mut modal, KeyCode::Enter);
        assert!(modal.is_dirty());
        assert_eq!(press_ctrl(&mut modal, 'z'), Outcome::Sync);
        assert!(!modal.is_dirty());
        assert_eq!(modal.state(), &SettingsState::default());
    }

    #[test]
    fn escape_restores_staged_values_before_it_closes() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Enter);
        assert!(modal.is_dirty());
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Close);
        assert_eq!(modal.state(), &SettingsState::default());
    }

    #[test]
    fn the_highlight_stops_at_both_ends() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Up);
        assert_eq!(modal.selected(), 0);
        for _ in 0..20 {
            press(&mut modal, KeyCode::Down);
        }
        assert_eq!(modal.selected(), Category::Appearance.labels().len() - 1);
    }

    #[test]
    fn escape_closes_when_nothing_is_staged() {
        let mut modal = modal();
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn typing_filters_the_rows_through_the_shared_matcher() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Char('g'));
        let rows = modal.rows();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].0, "glyphs");
        assert_eq!(modal.query(), "g");
        // Enter cycles the row the search left, not registry row 0.
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        assert_eq!(modal.state().glyphs, "ascii");
    }

    #[test]
    fn escape_clears_the_search_before_it_closes() {
        let mut modal = modal();
        for character in "the".chars() {
            press(&mut modal, KeyCode::Char(character));
        }
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Stay);
        assert_eq!(modal.query(), "");
        assert_eq!(modal.rows().len(), Category::Appearance.labels().len());
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn backspace_restores_the_full_list() {
        let mut modal = modal();
        press(&mut modal, KeyCode::Char('x'));
        press(&mut modal, KeyCode::Char('y'));
        assert!(modal.rows().is_empty(), "nothing matches xy");
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Sync);
        press(&mut modal, KeyCode::Backspace);
        press(&mut modal, KeyCode::Backspace);
        assert_eq!(modal.rows().len(), Category::Appearance.labels().len());
    }

    #[test]
    fn the_highlight_stays_inside_a_filtered_list() {
        let mut modal = modal();
        for character in "the".chars() {
            press(&mut modal, KeyCode::Char(character));
        }
        for _ in 0..10 {
            press(&mut modal, KeyCode::Down);
        }
        assert_eq!(modal.selected(), 0, "one row, so the cursor stays on it");
    }

    #[test]
    fn a_save_result_stays_until_the_next_change() {
        let mut modal = modal();
        modal.set_status("saved to /tmp/config.toml", false);
        assert_eq!(modal.status(), Some(("saved to /tmp/config.toml", false)));
        press(&mut modal, KeyCode::Down);
        assert!(modal.status().is_some(), "moving the cursor keeps it");
        press(&mut modal, KeyCode::Enter);
        assert!(modal.status().is_none(), "a new preview clears it");

        modal.set_status("not saved: changed on disk", true);
        assert_eq!(modal.status().map(|(_, error)| error), Some(true));
        press_ctrl(&mut modal, 'z');
        assert!(modal.status().is_none(), "an undo clears it");
    }

    #[test]
    fn tab_walks_the_categories_and_escape_comes_back() {
        let mut modal = modal();
        assert_eq!(modal.category(), Category::Appearance);
        assert_eq!(press(&mut modal, KeyCode::Tab), Outcome::Stay);
        assert_eq!(modal.category(), Category::Effects);
        assert_eq!(modal.rows().len(), Category::Effects.labels().len());
        assert_eq!(press(&mut modal, KeyCode::Tab), Outcome::Stay);
        assert_eq!(modal.category(), Category::Keys);
        assert_eq!(press(&mut modal, KeyCode::Enter), Outcome::Stay);
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Stay);
        assert_eq!(modal.category(), Category::Effects);
        assert_eq!(press(&mut modal, KeyCode::BackTab), Outcome::Stay);
        assert_eq!(modal.category(), Category::Appearance);
    }

    #[test]
    fn the_keys_category_lists_and_filters_effective_chords() {
        let mut modal = modal().with_keys(
            vec![
                ("pin".to_owned(), "f8".to_owned()),
                ("workspace".to_owned(), "f5".to_owned()),
            ],
            Some("`f5` already bound to inspect".to_owned()),
        );
        press(&mut modal, KeyCode::Tab);
        press(&mut modal, KeyCode::Tab);
        assert_eq!(modal.category(), Category::Keys);
        assert_eq!(modal.key_rows().len(), 2);
        press(&mut modal, KeyCode::Char('p'));
        assert_eq!(modal.key_rows(), vec![("pin".to_owned(), "f8".to_owned())]);
        assert_eq!(modal.key_error(), Some("`f5` already bound to inspect"));
    }

    #[test]
    fn a_conflict_offers_reload_overwrite_or_escape() {
        let mut modal = modal();
        modal.set_conflict();
        assert!(modal.conflict());
        assert_eq!(press(&mut modal, KeyCode::Char('r')), Outcome::ReloadConfig);
        assert!(!modal.conflict());

        modal.set_conflict();
        assert_eq!(
            press(&mut modal, KeyCode::Char('o')),
            Outcome::OverwriteConfig
        );
        assert!(!modal.conflict());

        modal.set_status("not saved", true);
        modal.set_conflict();
        assert_eq!(press(&mut modal, KeyCode::Esc), Outcome::Stay);
        assert!(!modal.conflict());
        assert!(modal.status().is_none(), "dismissing clears the result");
    }

    #[test]
    fn sources_and_timing_name_where_a_value_came_from() {
        let mut sources = [None; 7];
        sources[2] = Some("environment");
        sources[0] = Some("config");
        let mut modal = modal().with_sources(sources);
        assert_eq!(modal.source("theme"), "config");
        assert_eq!(modal.source("glyphs"), "environment");
        assert_eq!(modal.source("welcome"), "default");
        assert!(modal.timing("glyphs").contains("environment-owned"));
        assert!(modal.timing("theme").contains("saved for the next launch"));
        press(&mut modal, KeyCode::Enter);
        assert!(
            modal.timing("theme").contains("preview only"),
            "a staged row says so: {}",
            modal.timing("theme")
        );
        assert!(modal.timing("welcome").contains("applies now"));
    }

    #[test]
    fn every_setting_writes_a_toml_literal() {
        assert_eq!(Setting::Theme("mono".to_owned()).toml(), "\"mono\"");
        assert_eq!(Setting::Title(false).toml(), "false");
        assert_eq!(Setting::Welcome(true).key(), "welcome");
    }
}
