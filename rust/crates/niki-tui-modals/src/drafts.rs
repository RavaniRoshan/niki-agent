//! The parked-draft shelf: named prompts set aside during work.
//!
//! A row is a name and the first line the draft would send, so a draft is
//! recognised before it is recalled. `Enter` puts it back in the composer;
//! `d` removes it after the overlay closes; typing filters through the shared
//! fuzzy matcher. Nothing here sends a prompt or calls a provider.

use std::ops::Range;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use crate::Outcome;

/// How many rows the shelf draws before it scrolls with the highlight.
pub const MAX_ROWS: usize = 10;

/// One parked draft, as the shelf lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftEntry {
    /// Store row id, which recall and removal take.
    pub id: i64,
    /// The name the person gave it.
    pub name: String,
    /// The first line of the text, or `(empty)`.
    pub preview: String,
    /// How many images the draft carries.
    pub images: usize,
}

impl DraftEntry {
    /// Build a row from a stored draft.
    #[must_use]
    pub fn new(id: i64, name: &str, text: &str, images: usize) -> Self {
        let preview = text
            .lines()
            .next()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .unwrap_or("(empty)")
            .to_owned();
        Self {
            id,
            name: name.to_owned(),
            preview,
            images,
        }
    }

    /// The attachment count in words, for the row's detail.
    #[must_use]
    pub fn image_label(&self) -> String {
        match self.images {
            0 => String::new(),
            1 => "1 image".to_owned(),
            count => format!("{count} images"),
        }
    }
}

/// The shelf: a filterable list of parked drafts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DraftPicker {
    entries: Vec<DraftEntry>,
    visible: Vec<usize>,
    filter: String,
    selected: usize,
    /// The row being renamed and the name typed so far.
    editing: Option<(i64, String)>,
}

impl DraftPicker {
    /// A shelf over `entries`, in the order the store listed them.
    #[must_use]
    pub fn new(entries: Vec<DraftEntry>) -> Self {
        let visible = (0..entries.len()).collect();
        Self {
            entries,
            visible,
            filter: String::new(),
            selected: 0,
            editing: None,
        }
    }

    /// Every draft, filtered or not.
    #[must_use]
    pub fn entries(&self) -> &[DraftEntry] {
        &self.entries
    }

    /// What has been typed into the filter.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether the shelf holds any draft at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// How many rows the filter leaves.
    #[must_use]
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    /// Whether the filter leaves no row.
    #[must_use]
    pub fn is_filtered_empty(&self) -> bool {
        !self.is_empty() && self.visible.is_empty()
    }

    /// The row at a position in the filtered list.
    #[must_use]
    pub fn row(&self, index: usize) -> Option<&DraftEntry> {
        self.visible
            .get(index)
            .and_then(|index| self.entries.get(*index))
    }

    /// Index of the highlighted row in the filtered list.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The highlighted row, when the filter leaves one.
    #[must_use]
    pub fn highlighted(&self) -> Option<&DraftEntry> {
        self.row(self.selected)
    }

    /// The rows to draw: at most [`MAX_ROWS`], scrolled to keep the highlight.
    #[must_use]
    pub fn window(&self) -> Range<usize> {
        let start = self.selected.saturating_add(1).saturating_sub(MAX_ROWS);
        start..self.visible.len().min(start + MAX_ROWS)
    }

    /// The name being typed while a row is renamed, if any.
    #[must_use]
    pub fn editing(&self) -> Option<&str> {
        self.editing.as_ref().map(|(_, name)| name.as_str())
    }

    /// Handle one key press: rename, filter, move, recall, delete or close.
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        let chord = key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);
        if let Some((id, name)) = &mut self.editing {
            match key.code {
                KeyCode::Esc => {
                    self.editing = None;
                    return Outcome::Stay;
                }
                KeyCode::Enter => {
                    let name = name.trim().to_owned();
                    if name.is_empty() {
                        return Outcome::Stay;
                    }
                    let id = *id;
                    self.editing = None;
                    return Outcome::Rename(id, name);
                }
                KeyCode::Backspace => {
                    name.pop();
                    return Outcome::Stay;
                }
                KeyCode::Char(character) if !chord => {
                    name.push(character);
                    return Outcome::Stay;
                }
                _ => return Outcome::Stay,
            }
        }
        if key.code == KeyCode::Char('r') && key.modifiers.contains(KeyModifiers::CONTROL) {
            if let Some(entry) = self.highlighted() {
                self.editing = Some((entry.id, entry.name.clone()));
            }
            return Outcome::Stay;
        }
        match key.code {
            KeyCode::Esc => Outcome::Close,
            KeyCode::Enter => self
                .highlighted()
                .map_or(Outcome::Close, |entry| Outcome::Draft(entry.id)),
            KeyCode::Delete => self
                .highlighted()
                .map_or(Outcome::Stay, |entry| Outcome::DeleteDraft(entry.id)),
            KeyCode::Down | KeyCode::Char('j') if !chord => {
                self.step(1);
                Outcome::Stay
            }
            KeyCode::Up | KeyCode::Char('k') if !chord => {
                self.step(-1);
                Outcome::Stay
            }
            KeyCode::Home => {
                self.selected = 0;
                Outcome::Stay
            }
            KeyCode::End => {
                self.selected = self.visible.len().saturating_sub(1);
                Outcome::Stay
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.refilter();
                Outcome::Stay
            }
            KeyCode::Char(character) if !chord => {
                self.filter.push(character);
                self.refilter();
                Outcome::Stay
            }
            _ => Outcome::Stay,
        }
    }

    /// Move one row and stop at either end: the list never wraps.
    fn step(&mut self, direction: isize) {
        let Some(last) = self.visible.len().checked_sub(1) else {
            self.selected = 0;
            return;
        };
        self.selected = if direction < 0 {
            self.selected.saturating_sub(1)
        } else {
            self.selected.saturating_add(1).min(last)
        };
    }

    /// Recompute the matching rows and keep the highlight on its draft.
    fn refilter(&mut self) {
        let needle = self.filter.trim();
        let was_on = self.highlighted().map(|entry| entry.id);
        let mut hits: Vec<(u32, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(index, entry)| {
                if needle.is_empty() {
                    return Some((0, index));
                }
                [entry.name.as_str(), entry.preview.as_str()]
                    .iter()
                    .filter_map(|field| niki_fuzzy::best(needle, field))
                    .max_by_key(|found| found.score)
                    .map(|found| (found.score, index))
            })
            .collect();
        hits.sort_by(|(left_score, left), (right_score, right)| {
            right_score.cmp(left_score).then_with(|| left.cmp(right))
        });
        self.visible = hits.into_iter().map(|(_, index)| index).collect();
        self.selected = was_on
            .and_then(|id| {
                self.visible
                    .iter()
                    .position(|index| self.entries[*index].id == id)
            })
            .unwrap_or(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picker() -> DraftPicker {
        DraftPicker::new(vec![
            DraftEntry::new(1, "shorter error", "keep this\nand this", 1),
            DraftEntry::new(2, "two-line header", "make the header compact", 0),
        ])
    }

    fn press(picker: &mut DraftPicker, code: KeyCode) -> Outcome {
        picker.handle_key(KeyEvent::new(code, KeyModifiers::NONE))
    }

    #[test]
    fn a_row_shows_its_name_first_line_and_images() {
        let picker = picker();
        assert_eq!(picker.row(0).expect("row").name, "shorter error");
        assert_eq!(picker.row(0).expect("row").preview, "keep this");
        assert_eq!(picker.row(0).expect("row").image_label(), "1 image");
    }

    #[test]
    fn typing_ranks_the_named_draft_first() {
        let mut picker = picker();
        for character in "two".chars() {
            press(&mut picker, KeyCode::Char(character));
        }
        assert_eq!(picker.len(), 1);
        assert_eq!(picker.highlighted().expect("row").id, 2);
    }

    #[test]
    fn enter_recalls_and_delete_removes_the_highlight() {
        let mut picker = picker();
        assert_eq!(press(&mut picker, KeyCode::Enter), Outcome::Draft(1));
        assert_eq!(press(&mut picker, KeyCode::Delete), Outcome::DeleteDraft(1));
        assert_eq!(press(&mut picker, KeyCode::Esc), Outcome::Close);
    }

    #[test]
    fn a_typed_d_filters_rather_than_deleting() {
        let mut picker = picker();
        press(&mut picker, KeyCode::Char('d'));
        assert_eq!(picker.filter(), "d");
    }

    #[test]
    fn ctrl_r_edits_the_highlighted_name_and_enter_renames_it() {
        let mut picker = picker();
        assert_eq!(press(&mut picker, KeyCode::Char('r')), Outcome::Stay);
        assert_eq!(picker.filter(), "r", "a plain r still filters");
        let mut picker = super::tests::picker();
        picker.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(picker.editing(), Some("shorter error"));
        for _ in 0.."shorter error".len() {
            press(&mut picker, KeyCode::Backspace);
        }
        for character in "shorter failure".chars() {
            press(&mut picker, KeyCode::Char(character));
        }
        assert_eq!(
            press(&mut picker, KeyCode::Enter),
            Outcome::Rename(1, "shorter failure".to_owned())
        );
        assert_eq!(picker.editing(), None);
    }

    #[test]
    fn escape_leaves_the_rename_without_saving() {
        let mut picker = picker();
        picker.handle_key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::CONTROL));
        assert_eq!(press(&mut picker, KeyCode::Esc), Outcome::Stay);
        assert_eq!(picker.editing(), None);
    }

    #[test]
    fn an_empty_shelf_says_so_and_enter_closes() {
        let mut picker = DraftPicker::default();
        assert!(picker.is_empty());
        assert_eq!(press(&mut picker, KeyCode::Enter), Outcome::Close);
    }
}
