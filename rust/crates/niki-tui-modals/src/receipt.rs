//! The prompt receipt: what the draft will send, item by item.
//!
//! The composer already carries attachments as text and image chips. This
//! sheet lists those items beside the plain words, names the revision the
//! evidence belongs to, and removes one item without touching the rest of the
//! draft. It sends nothing and calls no provider.

use crossterm::event::{KeyCode, KeyEvent};

use crate::Outcome;

/// Rows the item list draws before it scrolls.
pub const MAX_ITEMS: usize = 8;
/// Preview rows the detail pane draws at once.
pub const PREVIEW_ROWS: usize = 10;

/// What removing an item deletes from the draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptTarget {
    /// An attached reference, by the exact text the attach action inserted.
    Text(String),
    /// An image, by the chip that stands for it.
    Image(String),
}

/// One attached item, as the receipt lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptItem {
    /// The first line of the reference, or the image's chip.
    pub label: String,
    /// Size, kind and revision in one line.
    pub detail: String,
    /// The first bounded lines of the item, for the detail pane.
    pub preview: Vec<String>,
    /// What removing the item deletes.
    pub target: ReceiptTarget,
}

/// The receipt: facts about the next request, the items, and one selection.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiptModal {
    items: Vec<ReceiptItem>,
    facts: Vec<String>,
    selected: usize,
    scroll: usize,
}

impl ReceiptModal {
    /// A receipt over `items`, with `facts` describing the request.
    #[must_use]
    pub fn new(items: Vec<ReceiptItem>, facts: Vec<String>) -> Self {
        Self {
            items,
            facts,
            selected: 0,
            scroll: 0,
        }
    }

    /// The request facts, in the order the app built them.
    #[must_use]
    pub fn facts(&self) -> &[String] {
        &self.facts
    }

    /// Every attached item.
    #[must_use]
    pub fn items(&self) -> &[ReceiptItem] {
        &self.items
    }

    /// The highlighted item.
    #[must_use]
    pub fn selected(&self) -> usize {
        self.selected
    }

    /// The selected item, when there is one.
    #[must_use]
    pub fn selected_item(&self) -> Option<&ReceiptItem> {
        self.items.get(self.selected)
    }

    /// The visible row range, following the highlight.
    #[must_use]
    pub fn window(&self) -> std::ops::Range<usize> {
        let start = self
            .selected
            .saturating_sub(MAX_ITEMS / 2)
            .min(self.items.len().saturating_sub(MAX_ITEMS));
        start..(start + MAX_ITEMS).min(self.items.len())
    }

    /// The preview rows to draw, starting at the scroll offset.
    #[must_use]
    pub fn preview(&self) -> Vec<String> {
        let Some(item) = self.selected_item() else {
            return Vec::new();
        };
        item.preview
            .iter()
            .skip(self.scroll)
            .take(PREVIEW_ROWS)
            .cloned()
            .collect()
    }

    /// Handle one key press.
    pub fn handle_key(&mut self, key: KeyEvent) -> Outcome {
        match key.code {
            KeyCode::Esc => Outcome::Close,
            KeyCode::Up => {
                self.selected = self.selected.saturating_sub(1);
                self.scroll = 0;
                Outcome::Stay
            }
            KeyCode::Down => {
                if self.selected + 1 < self.items.len() {
                    self.selected += 1;
                }
                self.scroll = 0;
                Outcome::Stay
            }
            KeyCode::PageUp => {
                self.scroll = self.scroll.saturating_sub(PREVIEW_ROWS);
                Outcome::Stay
            }
            KeyCode::PageDown => {
                let lines = self.selected_item().map_or(0, |item| item.preview.len());
                self.scroll = (self.scroll + PREVIEW_ROWS).min(lines.saturating_sub(1));
                Outcome::Stay
            }
            KeyCode::Delete | KeyCode::Char('d')
                if !key
                    .modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                match self.selected_item() {
                    Some(item) => Outcome::ReceiptRemove(item.target.clone()),
                    None => Outcome::Stay,
                }
            }
            _ => Outcome::Stay,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::KeyModifiers;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn item(label: &str) -> ReceiptItem {
        ReceiptItem {
            label: label.to_owned(),
            detail: "1 line".to_owned(),
            preview: vec!["body".to_owned()],
            target: ReceiptTarget::Text(label.to_owned()),
        }
    }

    #[test]
    fn removing_returns_the_selected_target_and_the_edges_stop() {
        let mut modal = ReceiptModal::new(vec![item("row 1"), item("row 2")], Vec::new());
        assert_eq!(modal.handle_key(key(KeyCode::Down)), Outcome::Stay);
        assert_eq!(modal.selected(), 1);
        assert_eq!(
            modal.handle_key(key(KeyCode::Delete)),
            Outcome::ReceiptRemove(ReceiptTarget::Text("row 2".to_owned()))
        );
        modal.handle_key(key(KeyCode::Down));
        assert_eq!(
            modal.selected(),
            1,
            "two items cannot scroll past the second"
        );
    }

    #[test]
    fn the_window_follows_the_highlight() {
        let items = (0..20).map(|i| item(&format!("row {i}"))).collect();
        let mut modal = ReceiptModal::new(items, Vec::new());
        for _ in 0..19 {
            modal.handle_key(key(KeyCode::Down));
        }
        assert_eq!(modal.window(), 12..20);
    }
}
