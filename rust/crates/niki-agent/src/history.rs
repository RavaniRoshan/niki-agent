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
//! Since tool calls were recorded with their ids, a surface also keeps the
//! model's own conversation beside the rows ([`save`]), and [`restore`] reads
//! that back first: tool calls, their results and compaction summaries come
//! back exactly as the model last saw them. Rows written after the snapshot,
//! and every session from before it existed, fall back to [`from_stored`].
//!
//! The fallback is documented at [`from_stored`]; it is what the headless,
//! editor and screen surfaces all use, so they cannot drift apart.

use std::path::Path;

use niki_provider::{Image, Message, Role, ToolCall};
use niki_session::{Message as StoredMessage, SavedImage, SessionError, SessionId, SessionStore};
use serde_json::{Value, json};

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

/// Keep the model's conversation for `session`, so a resume can give back the
/// tool calls and results a row-by-row rebuild cannot.
///
/// Images are written once to the store's media directory and referenced by
/// digest, as message rows do. Call it after the turn's rows are written: the
/// snapshot covers every row that exists when it is taken.
///
/// # Errors
///
/// Returns the store's error when an image or the snapshot cannot be written.
pub fn save(
    store: &SessionStore,
    session: &SessionId,
    messages: &[Message],
) -> Result<(), SessionError> {
    let mut encoded = Vec::with_capacity(messages.len());
    for message in messages {
        let mut images = Vec::with_capacity(message.images.len());
        for image in &message.images {
            let saved = store.put_media(image)?;
            images.push(json!({
                "name": saved.name,
                "media_type": saved.media_type,
                "width": saved.width,
                "height": saved.height,
                "digest": saved.digest,
            }));
        }
        let calls: Vec<Value> = message
            .tool_calls
            .iter()
            .map(|call| json!({"id": call.id, "name": call.name, "arguments": call.arguments}))
            .collect();
        encoded.push(json!({
            "role": message.role.to_string(),
            "content": message.content,
            "images": images,
            "tool_calls": calls,
            "tool_call_id": message.tool_call_id,
        }));
    }
    let payload = json!({"version": 1, "messages": encoded}).to_string();
    store.save_history(session, &payload)
}

/// Rebuild the model's conversation for `session`: the saved snapshot when
/// there is one, then the rows written after it.
///
/// A missing or unreadable snapshot falls back to [`from_stored`] over every
/// row, so an older session resumes exactly as it did before.
#[must_use]
pub fn restore(
    store: &SessionStore,
    session: &SessionId,
    rows: &[StoredMessage],
) -> (Vec<Message>, ReplayReport) {
    let media = store.media_dir();
    let snapshot = store
        .history(session)
        .ok()
        .flatten()
        .and_then(|(payload, watermark)| {
            decode(&payload, media.as_deref()).map(|decoded| (decoded, watermark))
        });
    let Some(((mut messages, missing_images), watermark)) = snapshot else {
        return from_stored(rows, media.as_deref());
    };
    let later: Vec<StoredMessage> = rows
        .iter()
        .filter(|row| row.id > watermark)
        .cloned()
        .collect();
    let (rest, mut report) = from_stored(&later, media.as_deref());
    messages.extend(rest);
    report.missing_images += missing_images;
    (messages, report)
}

/// Read a snapshot back, counting images whose bytes are gone.
fn decode(payload: &str, media: Option<&Path>) -> Option<(Vec<Message>, usize)> {
    let value: Value = serde_json::from_str(payload).ok()?;
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }
    let mut missing = 0;
    let mut messages = Vec::new();
    for item in value.get("messages")?.as_array()? {
        let role = match item.get("role")?.as_str()? {
            "user" => Role::User,
            "assistant" => Role::Assistant,
            "tool" => Role::Tool,
            _ => return None,
        };
        let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
        let mut images = Vec::new();
        for saved in item
            .get("images")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let saved = SavedImage {
                name: saved.get("name")?.as_str()?.to_owned(),
                media_type: saved.get("media_type")?.as_str()?.to_owned(),
                width: u32::try_from(saved.get("width")?.as_u64()?).ok()?,
                height: u32::try_from(saved.get("height")?.as_u64()?).ok()?,
                digest: saved.get("digest")?.as_str()?.to_owned(),
            };
            match media.and_then(|dir| SessionStore::image(dir, &saved)) {
                Some(image) => images.push(image),
                None => missing += 1,
            }
        }
        let mut tool_calls = Vec::new();
        for call in item
            .get("tool_calls")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            tool_calls.push(ToolCall {
                id: call.get("id")?.as_str()?.to_owned(),
                name: call.get("name")?.as_str()?.to_owned(),
                arguments: call.get("arguments")?.as_str()?.to_owned(),
            });
        }
        messages.push(Message {
            role,
            content: text("content").unwrap_or_default(),
            images,
            tool_calls,
            tool_call_id: text("tool_call_id"),
        });
    }
    Some((messages, missing))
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

    #[test]
    fn a_saved_history_restores_tool_calls_results_and_later_rows() {
        let (temp, store) = store();
        let session = store.create(temp.path()).expect("create");
        store
            .append(&session, "user", "read lib.rs")
            .expect("append");
        store
            .append(&session, "tool_call", "read_file {}")
            .expect("append");
        store
            .append(&session, "assistant", "it reads the entry point")
            .expect("append");
        let call = ToolCall {
            id: "toolu_1".to_owned(),
            name: "read_file".to_owned(),
            arguments: r#"{"file_path":"lib.rs"}"#.to_owned(),
        };
        let mut asked = Message::assistant("");
        asked.tool_calls.push(call.clone());
        let conversation = vec![
            Message::user_with_images("read lib.rs", vec![png()]),
            asked,
            Message::tool_result(&call, "fn main() {}"),
            Message::assistant("it reads the entry point"),
        ];
        save(&store, &session, &conversation).expect("save");
        // A row written after the snapshot, for instance by an older build.
        store.append(&session, "user", "and now?").expect("append");

        let rows = store.load(&session).expect("load");
        let (messages, report) = restore(&store, &session, &rows);
        assert_eq!(&messages[..4], &conversation[..]);
        assert_eq!(messages[4], Message::user("and now?"));
        assert!(report.is_complete(), "{report:?}");
    }

    #[test]
    fn a_session_without_a_snapshot_restores_as_it_always_did() {
        let (temp, store) = store();
        let session = store.create(temp.path()).expect("create");
        store.append(&session, "user", "hello").expect("append");
        store
            .append(&session, "tool_call", "read_file {}")
            .expect("append");
        let rows = store.load(&session).expect("load");
        let (messages, report) = restore(&store, &session, &rows);
        assert_eq!(messages, vec![Message::user("hello")]);
        assert_eq!(report.skipped_tool_rows, 1);
    }
}
