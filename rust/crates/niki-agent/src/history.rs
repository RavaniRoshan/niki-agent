//! Rebuild the model-visible conversation from stored rows.
//!
//! A session store keeps every row a surface wrote: prompts, answers, tool
//! calls and tool results. The model can only be given back what it can answer:
//! a tool result needs the provider's call id, and rows written before call ids
//! were recorded do not carry one. This module rebuilds the supported part and
//! reports what it left out, so a caller can say so instead of inventing a
//! pairing.
//!
//! The rules:
//!
//! - `user` rows become user messages, with the stored images whose bytes are
//!   still on disk attached; a missing image is counted, not fabricated.
//! - `assistant` rows become assistant messages.
//! - `tool_call`, `tool_result`, `tool_error` and `error` rows are skipped and
//!   counted. Replaying a result without its call would be a malformed request.
//!
//! The fallback is documented at [`from_stored`]; it is what the headless,
//! editor and screen surfaces all use, so they cannot drift apart.

use std::path::Path;

use niki_provider::{Image, Message};
use niki_session::{Message as StoredMessage, SessionStore};

/// What a rebuild could not carry over.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplayReport {
    /// Stored image references whose bytes are no longer on disk.
    pub missing_images: usize,
    /// Tool rows left out because the store has no call id for them.
    pub skipped_tool_rows: usize,
}

impl ReplayReport {
    /// Whether the rebuild lost nothing.
    #[must_use]
    pub fn is_complete(self) -> bool {
        self.missing_images == 0 && self.skipped_tool_rows == 0
    }
}

/// Rebuild the model-visible messages a stored session can still answer.
///
/// A row with no call id is never paired with a guessed one. That is why a
/// session written by an older build replays as prompts and answers only: the
/// tool rows are reported through [`ReplayReport::skipped_tool_rows`] and stay
/// in the store for the transcript.
#[must_use]
pub fn from_stored(rows: &[StoredMessage], media: Option<&Path>) -> (Vec<Message>, ReplayReport) {
    let mut messages = Vec::with_capacity(rows.len());
    let mut report = ReplayReport::default();
    for row in rows {
        match row.role.as_str() {
            "user" => {
                let images: Vec<Image> = media
                    .map(|dir| {
                        row.images
                            .iter()
                            .filter_map(|saved| SessionStore::image(dir, saved))
                            .collect()
                    })
                    .unwrap_or_default();
                report.missing_images += row.images.len() - images.len();
                if images.is_empty() {
                    messages.push(Message::user(row.content.clone()));
                } else {
                    messages.push(Message::user_with_images(row.content.clone(), images));
                }
            }
            "assistant" => messages.push(Message::assistant(row.content.clone())),
            "tool_call" | "tool_result" | "tool_error" => {
                report.skipped_tool_rows += 1;
            }
            _ => {}
        }
    }
    (messages, report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use niki_session::SessionStore;

    fn store() -> (tempfile::TempDir, SessionStore) {
        let temp = tempfile::tempdir().expect("temp");
        let store = SessionStore::open(temp.path().join("sessions.db")).expect("store");
        (temp, store)
    }

    fn png() -> Image {
        let mut bytes = b"\x89PNG\r\n\x1a\n".to_vec();
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&1u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        Image::from_bytes("shot.png", bytes).expect("a png header")
    }

    #[test]
    fn text_rows_rebuild_in_order_and_tool_rows_are_counted() {
        let (temp, store) = store();
        let session = store.create(temp.path()).expect("create");
        store
            .append(&session, "user", "read lib.rs")
            .expect("append");
        store
            .append(&session, "tool_call", "read_file {}")
            .expect("append");
        store
            .append(&session, "tool_result", "fn main() {}")
            .expect("append");
        store
            .append(&session, "assistant", "it reads the entry point")
            .expect("append");

        let rows = store.load(&session).expect("load");
        let (messages, report) = from_stored(&rows, None);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0], Message::user("read lib.rs"));
        assert_eq!(messages[1], Message::assistant("it reads the entry point"));
        assert_eq!(report.skipped_tool_rows, 2);
        assert_eq!(report.missing_images, 0);
        assert!(!report.is_complete());
    }

    #[test]
    fn a_missing_image_is_counted_and_the_text_is_kept() {
        let (temp, store) = store();
        let session = store.create(temp.path()).expect("create");
        store
            .append_with_images(&session, "user", "look", &[png()])
            .expect("append");
        let media = store.media_dir().expect("media dir");
        std::fs::remove_dir_all(&media).expect("remove media");

        let rows = store.load(&session).expect("load");
        let (messages, report) = from_stored(&rows, Some(&media));
        assert_eq!(messages.len(), 1);
        assert!(messages[0].images.is_empty());
        assert_eq!(report.missing_images, 1);
    }

    #[test]
    fn a_complete_replay_reports_nothing_lost() {
        let (temp, store) = store();
        let session = store.create(temp.path()).expect("create");
        store.append(&session, "user", "hello").expect("append");
        store.append(&session, "assistant", "hi").expect("append");
        let rows = store.load(&session).expect("load");
        let (_, report) = from_stored(&rows, None);
        assert!(report.is_complete());
    }
}
