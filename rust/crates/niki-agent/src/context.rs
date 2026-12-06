//! Context accounting: what the session has spent, and what the conversation
//! currently occupies.
//!
//! The token figures here are estimates. A provider reports exact usage for a
//! request it has seen; before sending one there is nothing to report with, so
//! [`estimate_tokens`] divides the text's character count by a fixed budget and
//! says so.

use niki_provider::{Message, Role};
use niki_tools::Registry;
use serde_json::Value;

/// Characters attributed to one token by [`estimate_tokens`].
const CHARS_PER_TOKEN: usize = 4;

/// Spending accumulated over every run of one agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SessionUsage {
    /// Prompt tokens the provider reported.
    pub input_tokens: u64,
    /// Completion tokens the provider reported.
    pub output_tokens: u64,
    /// Model turns taken.
    pub steps: u32,
}

impl SessionUsage {
    /// Input and output tokens together.
    #[must_use]
    pub fn total_tokens(self) -> u64 {
        self.input_tokens + self.output_tokens
    }
}

/// The conversation's size and what the session has spent so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextReport {
    /// Messages in the conversation.
    pub messages: usize,
    /// Estimated prompt tokens for the whole conversation, not counting the
    /// system prompt or the tool schemas the provider adds.
    pub estimated_tokens: usize,
    /// Prompt tokens the provider reported for the most recent model turn.
    pub last_input_tokens: u64,
    /// Completion tokens the provider reported for the most recent model turn.
    pub last_output_tokens: u64,
    /// Model turns taken over every run of this agent.
    pub steps: u32,
}

/// What one request would inject, and what it is estimated to cost.
///
/// A provider adds the system prompt and the tool array to every request;
/// [`ContextReport`] accounts only for the conversation. An audit splits the
/// three parts so a session can show where its prompt budget goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ContextAudit {
    /// Estimated tokens in the system prompt.
    pub system_tokens: usize,
    /// Estimated tokens in the tool array: each tool's name, description and
    /// serialised parameter schema.
    pub tool_schema_tokens: usize,
    /// Estimated tokens in the conversation.
    pub message_tokens: usize,
    /// Tools the request would declare.
    pub tool_count: usize,
}

impl ContextAudit {
    /// System prompt, tool array and conversation together.
    #[must_use]
    pub fn total_tokens(self) -> usize {
        self.system_tokens + self.tool_schema_tokens + self.message_tokens
    }
}

/// Audit what a request carrying `system`, `messages` and `tools` would inject.
///
/// The figures use the same character budget as [`estimate_tokens`]. Each tool
/// is charged for its name, its description and its parameter schema
/// serialised as JSON, laid end to end.
#[must_use]
pub fn audit_context(system: &str, messages: &[Message], tools: &Registry) -> ContextAudit {
    let (tool_schema_tokens, tool_count) = match tools.specs() {
        Value::Array(items) => {
            let tokens = items
                .iter()
                .map(|item| {
                    let name = item.get("name").and_then(Value::as_str).unwrap_or_default();
                    let description = item
                        .get("description")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let parameters = item
                        .get("parameters")
                        .map(|schema| serde_json::to_string(schema).unwrap_or_default())
                        .unwrap_or_default();
                    estimate_text_tokens(&format!("{name}{description}{parameters}"))
                })
                .sum();
            (tokens, items.len())
        }
        _ => (0, 0),
    };

    ContextAudit {
        system_tokens: estimate_text_tokens(system),
        tool_schema_tokens,
        message_tokens: estimate_tokens(messages),
        tool_count,
    }
}

/// What one compaction did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Compaction {
    /// Messages replaced by the summary.
    pub replaced: usize,
    /// Estimated tokens in the assistant message that replaced them.
    pub summary_tokens: usize,
}

/// Estimate the prompt tokens `messages` occupies.
///
/// The text of every message, plus the names and arguments of its tool calls,
/// is counted in characters and divided by four, rounded up. An image adds the
/// area rule the providers publish, which [`Message::token_cost`] owns. It is
/// an estimate: a real tokeniser splits on sub-word boundaries, and the wire
/// format adds per-message overhead this does not model.
#[must_use]
pub fn estimate_tokens(messages: &[Message]) -> usize {
    messages.iter().map(Message::token_cost).sum()
}

/// Estimate the tokens in one string, with the same rule as [`estimate_tokens`].
pub(crate) fn estimate_text_tokens(text: &str) -> usize {
    estimate_text_tokens_of(text.chars().count())
}

fn estimate_text_tokens_of(chars: usize) -> usize {
    chars.div_ceil(CHARS_PER_TOKEN)
}

/// The first index of the last `keep_last` turns, or zero when there is
/// nothing older to fold.
///
/// A turn starts at a user message; messages before the first user message —
/// the summary a previous compaction left — form a turn of their own.
pub(crate) fn keep_from(messages: &[Message], keep_last: usize) -> usize {
    let mut starts = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        if index == 0 || message.role == Role::User {
            starts.push(index);
        }
    }
    match starts.len().checked_sub(keep_last) {
        None => 0,
        Some(split) if split < starts.len() => starts[split],
        Some(_) => messages.len(),
    }
}

/// Tool output shorter than this is never elided: it costs little to keep.
const ELIDE_MIN_CHARS: usize = 1_024;

/// Replace the content of every tool result except the newest `keep_recent`
/// with a one-line note, returning how many were replaced.
///
/// The results stay in place, so every tool call keeps its answer and the
/// conversation stays well-formed; only the bulk the model has already read
/// goes. Short results and results already elided are left alone.
///
/// Each original goes to `archive` first, and the note names its id.
pub(crate) fn elide_tool_results(
    messages: &mut [Message],
    keep_recent: usize,
    archive: Option<&crate::Archive>,
) -> usize {
    let tool_indexes: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.role == Role::Tool)
        .map(|(index, _)| index)
        .collect();
    let older = tool_indexes.len().saturating_sub(keep_recent);
    let mut elided = 0;
    for &index in &tool_indexes[..older] {
        let chars = messages[index].content.chars().count();
        if chars < ELIDE_MIN_CHARS && messages[index].images.is_empty() {
            continue;
        }
        if messages[index].content.starts_with(ELIDED_PREFIX) {
            continue;
        }
        let back = match archive {
            Some(archive) => {
                let id = archive.push_message(&messages[index], &messages[..index]);
                format!("call `recall` with id {id} to read it again, or run the tool again")
            }
            None => "run the tool again if you need it".to_owned(),
        };
        let message = &mut messages[index];
        message.content = format!(
            "{ELIDED_PREFIX} {chars} characters{}; {back}]",
            if message.images.is_empty() {
                String::new()
            } else {
                format!(" and {} image(s)", message.images.len())
            }
        );
        message.images.clear();
        elided += 1;
    }
    elided
}

/// How an elided tool result begins.
const ELIDED_PREFIX: &str = "[earlier tool output removed to save context:";

/// Answer every tool call that has no result, returning how many were added.
///
/// A provider rejects a conversation where an assistant tool call is not
/// followed by its result. That happens when a turn is cancelled mid-call, or
/// when a history is rebuilt from a store that kept only text. The missing
/// result is inserted right after the results that do exist, saying the call
/// did not finish, so the model knows not to trust it.
pub(crate) fn repair_tool_pairs(messages: &mut Vec<Message>) -> usize {
    let mut added = 0;
    let mut index = 0;
    while index < messages.len() {
        if messages[index].role != Role::Assistant || messages[index].tool_calls.is_empty() {
            index += 1;
            continue;
        }
        let calls = messages[index].tool_calls.clone();
        let mut end = index + 1;
        let mut answered = std::collections::BTreeSet::new();
        while end < messages.len() && messages[end].role == Role::Tool {
            if let Some(id) = &messages[end].tool_call_id {
                answered.insert(id.clone());
            }
            end += 1;
        }
        let missing: Vec<Message> = calls
            .iter()
            .filter(|call| !answered.contains(&call.id))
            .map(|call| Message::tool_result(call, UNFINISHED))
            .collect();
        added += missing.len();
        let count = missing.len();
        messages.splice(end..end, missing);
        index = end + count;
    }
    added
}

/// The result a call gets when it never produced one.
pub(crate) const UNFINISHED: &str =
    "error: this call did not finish (the turn was cancelled or interrupted), so it has no result";

#[cfg(test)]
mod tests {
    use super::*;
    use niki_provider::ToolCall;

    fn turn(id: &str) -> Vec<Message> {
        vec![
            Message::user(format!("ask {id}")),
            Message::assistant(format!("answer {id}")),
        ]
    }

    #[test]
    fn the_estimate_counts_text_and_tool_arguments() {
        let mut message = Message::assistant("abcd");
        message.tool_calls.push(ToolCall {
            id: "call".to_owned(),
            name: "read".to_owned(),
            arguments: "{}".to_owned(),
        });
        assert_eq!(estimate_tokens(std::slice::from_ref(&message)), 3);
        assert_eq!(estimate_tokens(&[]), 0);
    }

    #[test]
    fn turn_boundaries_start_at_user_messages() {
        let messages = turn("one")
            .into_iter()
            .chain(turn("two"))
            .collect::<Vec<_>>();
        assert_eq!(keep_from(&messages, 1), 2);
        assert_eq!(keep_from(&messages, 2), 0);
        assert_eq!(keep_from(&messages, 3), 0);
        assert_eq!(keep_from(&messages, 0), 4);
    }

    #[test]
    fn a_leading_summary_is_a_turn_of_its_own() {
        let mut messages = vec![Message::assistant("summary")];
        messages.extend(turn("one"));
        messages.extend(turn("two"));
        assert_eq!(keep_from(&messages, 1), 3);
        assert_eq!(keep_from(&messages, 2), 1);
    }

    fn call(id: &str) -> ToolCall {
        ToolCall {
            id: id.to_owned(),
            name: "read_file".to_owned(),
            arguments: "{}".to_owned(),
        }
    }

    fn asks(ids: &[&str]) -> Message {
        let mut message = Message::assistant("");
        message.tool_calls = ids.iter().map(|id| call(id)).collect();
        message
    }

    #[test]
    fn older_large_tool_results_are_elided_and_recent_ones_kept() {
        let big = "x".repeat(ELIDE_MIN_CHARS + 10);
        let mut messages = vec![
            Message::user("go"),
            asks(&["a", "b", "c"]),
            Message::tool_result(&call("a"), big.clone()),
            Message::tool_result(&call("b"), "short"),
            Message::tool_result(&call("c"), big.clone()),
        ];
        assert_eq!(elide_tool_results(&mut messages, 1, None), 1);
        assert!(messages[2].content.starts_with(ELIDED_PREFIX));
        assert!(
            messages[2]
                .content
                .contains(&format!("{} characters", big.len()))
        );
        assert_eq!(messages[3].content, "short", "a short result costs little");
        assert_eq!(messages[4].content, big, "the newest result is kept");
        assert_eq!(
            elide_tool_results(&mut messages, 1, None),
            0,
            "an elided result is not elided twice"
        );
    }

    #[test]
    fn a_call_without_a_result_gets_one_in_place() {
        let mut messages = vec![
            Message::user("go"),
            asks(&["a", "b"]),
            Message::tool_result(&call("a"), "done"),
            Message::user("next"),
            asks(&["c"]),
        ];
        assert_eq!(repair_tool_pairs(&mut messages), 2);
        assert_eq!(messages.len(), 7);
        assert_eq!(messages[3].tool_call_id.as_deref(), Some("b"));
        assert_eq!(messages[3].content, UNFINISHED);
        assert_eq!(messages[4], Message::user("next"));
        assert_eq!(messages[6].tool_call_id.as_deref(), Some("c"));
        assert_eq!(
            repair_tool_pairs(&mut messages),
            0,
            "a whole history is left alone"
        );
    }
}
