//! What compaction and shrinking took out of the conversation, kept so the
//! model can read it again.
//!
//! Folding older turns into handoff notes and clearing old tool output keep a
//! long session inside the model's window, but each step loses detail. The
//! originals go to an [`Archive`] instead of being dropped, and the [`RecallTool`]
//! lets the model search them by words or reopen one by id. The archive lives
//! in memory for the session; it is bounded by [`ARCHIVE_BYTES`], oldest entries
//! first out.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard};

use niki_provider::{Message, Role};
use niki_tools::{Tool, ToolContext, ToolError, ToolOutput};
use serde_json::{Value, json};

/// The name the model calls.
pub const RECALL_TOOL: &str = "recall";

/// Text the archive keeps before it drops its oldest entries.
pub const ARCHIVE_BYTES: usize = 8 * 1024 * 1024;

/// The most a search answers with.
pub const SEARCH_BYTES: usize = 8 * 1024;

/// The most one reopened entry answers with.
pub const ENTRY_BYTES: usize = 16 * 1024;

/// Matches a search lists unless the model asks for fewer.
const SEARCH_RESULTS: usize = 5;

/// Characters of context on each side of a match in an excerpt.
const EXCERPT_RADIUS: usize = 160;

/// One archived message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Stable within the session, counting from 1.
    pub id: u64,
    /// Who wrote it: `user`, `assistant`, or `tool <name>`.
    pub label: String,
    /// The text as it was before it left the conversation.
    pub text: String,
}

/// One search result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    /// The entry's id, for [`Archive::get`].
    pub id: u64,
    /// The entry's label.
    pub label: String,
    /// The text around the first match, on one line.
    pub excerpt: String,
}

#[derive(Debug, Default)]
struct Inner {
    entries: VecDeque<Entry>,
    next: u64,
    bytes: usize,
}

/// The archive a session's agents share. Cloning is cheap and shares it.
#[derive(Debug, Clone, Default)]
pub struct Archive {
    inner: Arc<Mutex<Inner>>,
}

impl Archive {
    /// An empty archive.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // A panic while holding the lock leaves plain data behind; reading it
        // is still sound.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Keep `text` under `label` and return its id.
    pub fn push(&self, label: impl Into<String>, text: impl Into<String>) -> u64 {
        let mut inner = self.lock();
        inner.next += 1;
        let id = inner.next;
        let text = text.into();
        inner.bytes += text.len();
        inner.entries.push_back(Entry {
            id,
            label: label.into(),
            text,
        });
        while inner.bytes > ARCHIVE_BYTES && inner.entries.len() > 1 {
            if let Some(oldest) = inner.entries.pop_front() {
                inner.bytes -= oldest.text.len();
            }
        }
        id
    }

    /// How many entries the archive holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// Whether nothing has been archived.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.lock().entries.is_empty()
    }

    /// The entry with `id`, while it is still kept.
    #[must_use]
    pub fn get(&self, id: u64) -> Option<Entry> {
        self.lock()
            .entries
            .iter()
            .find(|entry| entry.id == id)
            .cloned()
    }

    /// The entries that match the words of `query`, best first.
    ///
    /// Matching ignores ASCII case. An entry that contains more of the words
    /// ranks first, then one with more occurrences, then the newer one.
    #[must_use]
    pub fn search(&self, query: &str, limit: usize) -> Vec<Hit> {
        let terms: Vec<String> = query
            .split(|character: char| !character.is_alphanumeric() && !"_-./:".contains(character))
            .filter(|term| term.chars().count() >= 2)
            .map(str::to_ascii_lowercase)
            .collect();
        if terms.is_empty() {
            return Vec::new();
        }
        let inner = self.lock();
        let mut ranked: Vec<(usize, usize, u64, Hit)> = Vec::new();
        for entry in &inner.entries {
            let folded = entry.text.to_ascii_lowercase();
            let mut distinct = 0;
            let mut total = 0;
            let mut first: Option<(usize, usize)> = None;
            for term in &terms {
                let count = folded.matches(term.as_str()).count();
                if count == 0 {
                    continue;
                }
                distinct += 1;
                total += count.min(20);
                if let Some(at) = folded.find(term.as_str())
                    && first.is_none_or(|(earliest, _)| at < earliest)
                {
                    first = Some((at, term.len()));
                }
            }
            let Some((at, len)) = first else {
                continue;
            };
            ranked.push((
                distinct,
                total,
                entry.id,
                Hit {
                    id: entry.id,
                    label: entry.label.clone(),
                    excerpt: excerpt(&entry.text, at, len),
                },
            ));
        }
        ranked.sort_by(|left, right| {
            right
                .0
                .cmp(&left.0)
                .then_with(|| right.1.cmp(&left.1))
                .then_with(|| right.2.cmp(&left.2))
        });
        ranked
            .into_iter()
            .take(limit)
            .map(|(_, _, _, hit)| hit)
            .collect()
    }

    /// Archive one message that is leaving the conversation, naming a tool
    /// result by the call it answers. `calls` is the history the message came
    /// from, used to find that call's name.
    pub(crate) fn push_message(&self, message: &Message, calls: &[Message]) -> u64 {
        let label = match message.role {
            Role::User => "user".to_owned(),
            Role::Assistant => "assistant".to_owned(),
            Role::Tool => {
                let name = message.tool_call_id.as_deref().and_then(|id| {
                    calls
                        .iter()
                        .flat_map(|earlier| earlier.tool_calls.iter())
                        .find(|call| call.id == id)
                        .map(|call| call.name.clone())
                });
                format!("tool {}", name.unwrap_or_else(|| "result".to_owned()))
            }
        };
        let mut text = message.content.clone();
        for call in &message.tool_calls {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&format!("[called {} {}]", call.name, call.arguments));
        }
        if !message.images.is_empty() {
            text.push_str(&format!(
                "\n[{} image(s) are not kept in the archive]",
                message.images.len()
            ));
        }
        self.push(label, text)
    }
}

/// The text around byte `at` (a match `len` bytes long), on one line.
fn excerpt(text: &str, at: usize, len: usize) -> String {
    let mut start = at.saturating_sub(EXCERPT_RADIUS);
    while !text.is_char_boundary(start) {
        start -= 1;
    }
    let mut end = (at + len + EXCERPT_RADIUS).min(text.len());
    while !text.is_char_boundary(end) {
        end += 1;
    }
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.push_str(
        &text[start..end]
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" "),
    );
    if end < text.len() {
        out.push('…');
    }
    out
}

/// The `recall` tool: search the archive, or reopen one entry.
#[derive(Debug, Clone)]
pub struct RecallTool {
    archive: Archive,
}

impl RecallTool {
    /// A tool over `archive`.
    #[must_use]
    pub fn new(archive: Archive) -> Self {
        Self { archive }
    }
}

impl Tool for RecallTool {
    fn name(&self) -> &str {
        RECALL_TOOL
    }

    fn description(&self) -> &str {
        "Read earlier parts of this conversation that were summarised or cleared to \
         save context. Pass `query` (words, paths, identifiers) to search them, or `id` \
         from a search result or a cleared tool output to read one in full."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "Words to look for in the archived messages."
                },
                "id": {
                    "type": "integer",
                    "description": "One archived entry to read in full."
                },
                "limit": {
                    "type": "integer",
                    "description": "How many matches to list (default 5, at most 20)."
                }
            },
            "additionalProperties": false
        })
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    async fn run(&self, args: Value, _ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        if let Some(id) = args.get("id") {
            let Some(id) = id.as_u64() else {
                return Err(ToolError::InvalidArguments(
                    "`id` must be a positive integer".to_owned(),
                ));
            };
            let Some(entry) = self.archive.get(id) else {
                return Ok(ToolOutput::new(format!(
                    "no archived entry {id}; search with `query` to find one"
                )));
            };
            return Ok(ToolOutput::new(render_entry(&entry)));
        }
        let Some(query) = args.get("query").and_then(Value::as_str) else {
            return Err(ToolError::InvalidArguments(
                "pass `query` to search or `id` to read one entry".to_owned(),
            ));
        };
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map_or(SEARCH_RESULTS, |limit| limit.clamp(1, 20) as usize);
        let hits = self.archive.search(query, limit);
        Ok(ToolOutput::new(render_hits(
            query,
            &hits,
            self.archive.len(),
        )))
    }
}

fn render_entry(entry: &Entry) -> String {
    let mut text = format!("#{} {}\n\n", entry.id, entry.label);
    if entry.text.len() <= ENTRY_BYTES {
        text.push_str(&entry.text);
        return text;
    }
    let mut cut = ENTRY_BYTES;
    while !entry.text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.push_str(&entry.text[..cut]);
    text.push_str(&format!(
        "\n\n[cut at 16 KiB; {} more bytes are not shown]",
        entry.text.len() - cut
    ));
    text
}

fn render_hits(query: &str, hits: &[Hit], kept: usize) -> String {
    if kept == 0 {
        return "nothing is archived in this session: archived messages are kept only \
                while the session runs, so what earlier notes describe is gone after a \
                restart"
            .to_owned();
    }
    if hits.is_empty() {
        return format!("nothing among the {kept} archived entries matches {query:?}");
    }
    let mut text = format!(
        "{} of the {kept} archived entries match {query:?}; pass `id` to read one in full:\n",
        hits.len()
    );
    for hit in hits {
        let line = format!("\n#{} {} — {}\n", hit.id, hit.label, hit.excerpt);
        if text.len() + line.len() > SEARCH_BYTES {
            text.push_str("\n(more matches are not shown; narrow the query)\n");
            break;
        }
        text.push_str(&line);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_ranks_entries_with_more_of_the_words_first() {
        let archive = Archive::new();
        archive.push("user", "the parser fails on empty input");
        let both = archive.push("tool read_file", "fn parse() { /* empty input guard */ }");
        archive.push("assistant", "nothing relevant here");

        let hits = archive.search("parse empty", 5);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[0].id, both, "{hits:?}");
        assert!(hits[0].excerpt.contains("empty input"));
        assert!(archive.search("zzz", 5).is_empty());
        assert!(
            archive.search("a", 5).is_empty(),
            "one-letter words are ignored"
        );
    }

    #[test]
    fn an_entry_reopens_by_id_and_a_long_one_is_cut() {
        let archive = Archive::new();
        let id = archive.push("tool shell", "x".repeat(ENTRY_BYTES + 10));
        let entry = archive.get(id).expect("kept");
        let shown = render_entry(&entry);
        assert!(shown.starts_with(&format!("#{id} tool shell")));
        assert!(
            shown.contains("[cut at 16 KiB; 10 more bytes"),
            "{}",
            &shown[shown.len() - 80..]
        );
        assert!(archive.get(id + 1).is_none());
    }

    #[test]
    fn the_oldest_entries_go_when_the_archive_is_full() {
        let archive = Archive::new();
        let first = archive.push("tool a", "a".repeat(ARCHIVE_BYTES / 2));
        let second = archive.push("tool b", "b".repeat(ARCHIVE_BYTES / 2));
        let third = archive.push("tool c", "c".repeat(16));
        assert!(archive.get(first).is_none());
        assert!(archive.get(second).is_some());
        assert!(archive.get(third).is_some());
    }

    #[test]
    fn an_excerpt_is_one_line_around_the_match() {
        let text = format!("{}\nneedle here\n{}", "é".repeat(400), "z".repeat(400));
        let at = text.find("needle").expect("present");
        let shown = excerpt(&text, at, "needle".len());
        assert!(shown.starts_with('…') && shown.ends_with('…'));
        assert!(shown.contains("needle here"));
        assert!(!shown.contains('\n'));
    }

    #[tokio::test]
    async fn the_tool_searches_and_reopens() {
        let dir = tempfile::tempdir().expect("dir");
        let ctx = ToolContext::new(dir.path()).expect("ctx");
        let archive = Archive::new();
        let id = archive.push("tool grep", "src/lib.rs:12: fn parse_header");
        let tool = RecallTool::new(archive);

        let found = tool
            .run(json!({"query": "parse_header"}), &ctx)
            .await
            .expect("search");
        assert!(
            found.text.contains(&format!("#{id} tool grep")),
            "{}",
            found.text
        );

        let opened = tool.run(json!({"id": id}), &ctx).await.expect("open");
        assert!(opened.text.contains("fn parse_header"));

        let missing = tool.run(json!({"id": 99}), &ctx).await.expect("answer");
        assert!(missing.text.contains("no archived entry 99"));
        assert!(tool.run(json!({}), &ctx).await.is_err());
    }
}
