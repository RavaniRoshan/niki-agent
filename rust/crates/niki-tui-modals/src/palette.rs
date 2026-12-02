//! The command palette: one search box over the commands and the workspace
//! actions, with the chord in force and the reason an action cannot run.
//!
//! Ranking is [`niki_fuzzy`]'s, so an exact name comes before a prefix, a prefix
//! before a fuzzy hit, and a disabled row is never hidden by a better-scoring
//! one: the row explains itself instead of disappearing.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use niki_fuzzy::Match;

use crate::Outcome;

/// Which surface a palette row runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteKind {
    /// A slash command, named with its leading slash.
    Command,
    /// A workspace action, named the way `[keys]` names it.
    Action,
}

/// One palette row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    /// What Enter would run.
    pub kind: PaletteKind,
    /// The command name or the action's `[keys]` name.
    pub key: String,
    /// What the row is called.
    pub label: String,
    /// One line describing it, or the reason it cannot run.
    pub detail: String,
    /// The chord in force, from the live keymap.
    pub chord: Option<String>,
    /// Why Enter would do nothing, when it would.
    pub disabled: Option<String>,
}

impl PaletteEntry {
    /// The row's searchable text: the name without the command's slash.
    #[must_use]
    pub fn searchable(&self) -> &str {
        self.key.trim_start_matches('/')
    }
}

/// What Enter selected, for the app to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteChoice {
    /// Which surface to run.
    pub kind: PaletteKind,
    /// The command name or action name.
    pub key: String,
}

/// The palette's state: every row, the query and the highlight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteModal {
    entries: Vec<PaletteEntry>,
    query: String,
    selected: usize,
}

/// Visible rows at once, so a short terminal still shows the way out.
const PAGE: usize = 12;

impl PaletteModal {
    /// A palette over `entries`, with an empty query.
    #[must_use]
    pub fn new(entries: Vec<PaletteEntry>) -> Self {
        Self {
            entries,
            query: String::new(),
            selected: 0,
        }
    }

    /// What has been typed.
    #[must_use]
    pub fn query(&self) -> &str {
        &self.query
    }

    /// The highlighted row, when the query matches anything.
    #[must_use]
    pub fn selected_entry(&self) -> Option<&PaletteEntry> {
        self.matches().get(self.selected).map(|(entry, _)| *entry)
    }

    /// The rows the query matches, best first.
    ///
    /// Ties keep the order the rows were given in, so commands stay in registry
    /// order and actions keep the order the palette declared.
    #[must_use]
    pub fn matches(&self) -> Vec<(&PaletteEntry, Match)> {
        let mut hits: Vec<(usize, &PaletteEntry, Match)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                niki_fuzzy::best(&self.query, entry.searchable())
                    .or_else(|| niki_fuzzy::best(&self.query, &entry.label))
                    .map(|found| (index, entry, found))
            })
            .collect();
        hits.sort_by(
            |(left_index, left, left_match), (right_index, right, right_match)| {
                right_match
                    .score
                    .cmp(&left_match.score)
                    .then_with(|| left_index.cmp(right_index))
                    .then_with(|| left.searchable().cmp(right.searchable()))
            },
        );
        hits.into_iter()
            .map(|(_, entry, found)| (entry, found))
            .collect()
    }

    /// The visible window of matches, centred on the highlight.
    #[must_use]
    pub fn window(&self) -> Vec<(usize, &PaletteEntry)> {
        let matches = self.matches();
        let len = matches.len();
        if len <= PAGE {
            return matches
                .iter()
                .enumerate()
                .map(|(index, (entry, _))| (index, *entry))
                .collect();
        }
        let start = self
            .selected
            .saturating_sub(PAGE / 2)
            .min(len.saturating_sub(PAGE));
        matches
            .iter()
            .enumerate()
            .skip(start)
            .take(PAGE)
            .map(|(index, (entry, _))| (index, *entry))
            .collect()
    }

    /// The index of the highlight, for the marker.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    fn clamp_selection(&mut self) {
        let len = self.matches().len();
        if len == 0 {
            self.selected = 0;
        } else {
            self.selected = self.selected.min(len - 1);
        }
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        match key.code {
            KeyCode::Esc => Outcome::Close,
            KeyCode::Enter => match self.selected_entry() {
                Some(entry) if entry.disabled.is_none() => Outcome::Palette(PaletteChoice {
                    kind: entry.kind,
                    key: entry.key.clone(),
                }),
                _ => Outcome::Stay,
            },
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                Outcome::Stay
            }
            KeyCode::Down => {
                self.selected = self.selected.saturating_add(1);
                self.clamp_selection();
                Outcome::Stay
            }
            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(PAGE);
                Outcome::Stay
            }
            KeyCode::PageDown => {
                self.selected = self.selected.saturating_add(PAGE);
                self.clamp_selection();
                Outcome::Stay
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.selected = 0;
                Outcome::Stay
            }
            KeyCode::Char(character) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                self.query.push(character);
                self.selected = 0;
                Outcome::Stay
            }
            _ => Outcome::Stay,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use niki_tui::Action;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn entry(key: &str, label: &str, disabled: Option<&str>) -> PaletteEntry {
        PaletteEntry {
            kind: PaletteKind::Action,
            key: key.to_owned(),
            label: label.to_owned(),
            detail: String::new(),
            chord: None,
            disabled: disabled.map(str::to_owned),
        }
    }

    #[test]
    fn an_exact_name_outranks_a_fuzzy_one() {
        let mut palette = PaletteModal::new(vec![
            entry("workspace", "workspace", None),
            entry("focus", "focus", None),
            entry("inspect", "inspect", None),
        ]);
        palette.query = "workspace".to_owned();
        let matches = palette.matches();
        assert_eq!(matches[0].0.label, "workspace");
    }

    #[test]
    fn a_command_is_found_without_its_slash() {
        let mut palette = PaletteModal::new(vec![PaletteEntry {
            kind: PaletteKind::Command,
            key: "/workspace".to_owned(),
            label: "/workspace".to_owned(),
            detail: "switch layout".to_owned(),
            chord: None,
            disabled: None,
        }]);
        palette.query = "work".to_owned();
        assert_eq!(palette.matches().len(), 1);
        assert_eq!(
            palette.selected_entry().map(|entry| entry.key.as_str()),
            Some("/workspace")
        );
    }

    #[test]
    fn typing_filters_and_escape_closes() {
        let mut palette = PaletteModal::new(vec![
            entry("focus", "focus", None),
            entry("pin", "pin", None),
        ]);
        for character in "pin".chars() {
            assert_eq!(
                palette.handle_key(key(KeyCode::Char(character))),
                Outcome::Stay
            );
        }
        assert_eq!(palette.matches().len(), 1);
        assert_eq!(palette.handle_key(key(KeyCode::Esc)), Outcome::Close);
        assert_eq!(palette.handle_key(key(KeyCode::Backspace)), Outcome::Stay);
        assert_eq!(palette.query(), "pi");
    }

    #[test]
    fn a_disabled_row_explains_itself_and_enter_does_nothing() {
        let mut palette =
            PaletteModal::new(vec![entry("inspect", "inspect", Some("no row selected"))]);
        assert_eq!(palette.matches().len(), 1);
        assert_eq!(palette.handle_key(key(KeyCode::Enter)), Outcome::Stay);
        assert_eq!(
            palette
                .selected_entry()
                .and_then(|entry| entry.disabled.as_deref()),
            Some("no row selected")
        );
    }

    #[test]
    fn enter_returns_the_choice_and_the_highlight_stops_at_the_end() {
        let mut palette = PaletteModal::new(vec![entry("focus", "focus", None)]);
        assert_eq!(
            palette.handle_key(key(KeyCode::Enter)),
            Outcome::Palette(PaletteChoice {
                kind: PaletteKind::Action,
                key: "focus".to_owned(),
            })
        );
        for _ in 0..4 {
            palette.handle_key(key(KeyCode::Down));
        }
        assert_eq!(palette.selected(), 0, "one row cannot scroll past itself");
        assert_eq!(Action::from_str("focus"), Some(Action::FocusNext));
    }
}
