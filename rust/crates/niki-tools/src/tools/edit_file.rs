use std::fs;

use serde_json::{Value, json};

use crate::{FileMutation, Tool, ToolContext, ToolError, ToolOutput, args, io_error};

/// Replace text in a file: one edit, or several applied in order as a unit.
pub struct EditFile;

impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn auto_allows_workspace_write(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Replace text in a workspace file. `old_string` should be copied from the file \
         (without read_file's line numbers) and be unique unless replace_all is true. \
         Line endings and trailing spaces are matched loosely; indentation is matched \
         loosely when the match is unique. Pass `edits` to apply more changes to the \
         same file in one call: every edit applies or none does."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "File path relative to the workspace root."
                },
                "old_string": {
                    "type": "string",
                    "description": "Text to replace. Must be unique unless replace_all is true."
                },
                "new_string": {
                    "type": "string",
                    "description": "Replacement text."
                },
                "replace_all": {
                    "type": "boolean",
                    "description": "Replace every occurrence instead of requiring a unique match."
                },
                "edits": {
                    "type": "array",
                    "description": "Further edits to the same file, applied in order after the first.",
                    "items": {
                        "type": "object",
                        "properties": {
                            "old_string": { "type": "string" },
                            "new_string": { "type": "string" },
                            "replace_all": { "type": "boolean" }
                        },
                        "required": ["old_string", "new_string"],
                        "additionalProperties": false
                    }
                }
            },
            "required": ["file_path", "old_string", "new_string"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let path = args::required_str_any(&args, &["file_path", "path"])?;
        let edits = edits(&args)?;

        let resolved = ctx.resolve(path)?;
        let metadata = fs::metadata(&resolved).map_err(|source| io_error(&resolved, source))?;
        if metadata.len() > crate::MAX_LOADED_FILE_BYTES {
            return Err(ToolError::InvalidArguments(format!(
                "{path} is {} bytes; an edit loads the whole file and the limit is {} bytes",
                metadata.len(),
                crate::MAX_LOADED_FILE_BYTES
            )));
        }
        let original =
            fs::read_to_string(&resolved).map_err(|source| io_error(&resolved, source))?;
        let relative = ctx.relative(&resolved);

        let mut updated = original.clone();
        let mut replacements = 0usize;
        let mut notes = Vec::new();
        let several = edits.len() > 1;
        for (index, edit) in edits.iter().enumerate() {
            let label = if several {
                format!("{relative} (edit {} of {})", index + 1, edits.len())
            } else {
                relative.clone()
            };
            let applied = apply(&updated, edit).map_err(|failure| failure.into_error(label))?;
            replacements += applied.count;
            if let Some(note) = applied.note {
                notes.push(if several {
                    format!("edit {}: {note}", index + 1)
                } else {
                    note.to_owned()
                });
            }
            updated = applied.text;
        }
        if updated == original {
            return Err(ToolError::InvalidArguments(format!(
                "the edit leaves {relative} unchanged; `old_string` and `new_string` are the same"
            )));
        }
        fs::write(&resolved, &updated).map_err(|source| io_error(&resolved, source))?;

        let mutation = FileMutation::new(
            &resolved,
            Some(original.as_bytes()),
            Some(updated.as_bytes()),
        );
        let mut text = format!(
            "edited {relative}: {replacements} replacement{}",
            if replacements == 1 { "" } else { "s" }
        );
        if !notes.is_empty() {
            text.push_str(&format!(" ({})", notes.join("; ")));
        }
        Ok(ToolOutput::new(text).with_mutations(vec![mutation]))
    }
}

/// One requested replacement.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Edit {
    old: String,
    new: String,
    replace_all: bool,
}

/// The first edit from the top-level fields, then any in `edits`.
fn edits(args: &Value) -> Result<Vec<Edit>, ToolError> {
    let first = Edit {
        old: args::required_str_any(args, &["old_string", "old"])?.to_owned(),
        new: args::required_str_any(args, &["new_string", "new"])?.to_owned(),
        replace_all: args::optional_bool(args, "replace_all")?.unwrap_or(false),
    };
    let mut all = vec![first];
    match args.get("edits") {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for (index, item) in items.iter().enumerate() {
                let field = |names: &[&str]| {
                    names
                        .iter()
                        .find_map(|name| item.get(*name).and_then(Value::as_str))
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            ToolError::InvalidArguments(format!(
                                "edits[{index}] needs `{}` as a string",
                                names[0]
                            ))
                        })
                };
                all.push(Edit {
                    old: field(&["old_string", "old"])?,
                    new: field(&["new_string", "new"])?,
                    replace_all: item
                        .get("replace_all")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                });
            }
        }
        Some(_) => {
            return Err(ToolError::InvalidArguments(
                "`edits` must be an array of {old_string, new_string} objects".to_owned(),
            ));
        }
    }
    for (index, edit) in all.iter().enumerate() {
        if edit.old.is_empty() {
            return Err(ToolError::InvalidArguments(if index == 0 {
                "`old_string` must not be empty; use write_file to create a file".to_owned()
            } else {
                format!("edits[{}] has an empty `old_string`", index - 1)
            }));
        }
    }
    Ok(all)
}

/// The result of one edit applied in memory.
#[derive(Debug)]
struct Applied {
    text: String,
    count: usize,
    /// How the match was found, when it was not exact.
    note: Option<&'static str>,
}

/// Why one edit could not be applied.
#[derive(Debug)]
enum Failure {
    NoMatch { hint: String },
    Ambiguous { count: usize, lines: Vec<usize> },
}

impl Failure {
    fn into_error(self, path: String) -> ToolError {
        match self {
            Self::NoMatch { hint } => ToolError::NoMatch { path, hint },
            Self::Ambiguous { count, mut lines } => {
                lines.dedup();
                let shown: Vec<String> = lines.iter().take(10).map(usize::to_string).collect();
                ToolError::AmbiguousMatch {
                    path,
                    count,
                    lines: format!(
                        " (at line{} {}{})",
                        if lines.len() == 1 { "" } else { "s" },
                        shown.join(", "),
                        if lines.len() > shown.len() {
                            ", …"
                        } else {
                            ""
                        }
                    ),
                }
            }
        }
    }
}

/// Apply one edit, trying an exact match first and then looser ones.
///
/// The looser tiers only ever accept a unique match (or every match with
/// `replace_all`), so they cannot silently change the wrong place:
///
/// 1. the exact text;
/// 2. the same text with the file's CRLF line endings;
/// 3. line by line, ignoring trailing whitespace;
/// 4. line by line, ignoring indentation, with `new` re-indented to match.
fn apply(text: &str, edit: &Edit) -> Result<Applied, Failure> {
    if let Some(applied) = exact(text, &edit.old, &edit.new, edit.replace_all, None)? {
        return Ok(applied);
    }
    let crlf = text.contains("\r\n");
    if crlf && !edit.old.contains('\r') {
        let old = edit.old.replace('\n', "\r\n");
        let new = edit.new.replace("\r\n", "\n").replace('\n', "\r\n");
        if let Some(applied) = exact(
            text,
            &old,
            &new,
            edit.replace_all,
            Some("matched with CRLF line endings"),
        )? {
            return Ok(applied);
        }
    }
    if !crlf && edit.old.contains("\r\n") {
        let old = edit.old.replace("\r\n", "\n");
        let new = edit.new.replace("\r\n", "\n");
        if let Some(applied) = exact(
            text,
            &old,
            &new,
            edit.replace_all,
            Some("matched with LF line endings"),
        )? {
            return Ok(applied);
        }
    }
    for tier in [Loose::TrailingSpace, Loose::Indentation] {
        if let Some(applied) = by_lines(text, edit, tier)? {
            return Ok(applied);
        }
    }
    if let Some(stripped) = strip_line_numbers(&edit.old) {
        let retry = Edit {
            old: stripped,
            new: strip_line_numbers(&edit.new).unwrap_or_else(|| edit.new.clone()),
            replace_all: edit.replace_all,
        };
        if let Ok(mut applied) = apply(text, &retry) {
            applied.note = Some("matched after removing read_file line numbers");
            return Ok(applied);
        }
    }
    Err(Failure::NoMatch {
        hint: closest(text, &edit.old),
    })
}

/// `old` without the `<number><TAB>` prefix `read_file` adds, when every
/// non-empty line carries one; `None` otherwise.
fn strip_line_numbers(text: &str) -> Option<String> {
    let mut stripped = Vec::new();
    let mut any = false;
    for line in text.split('\n') {
        if line.trim().is_empty() {
            stripped.push(line.to_owned());
            continue;
        }
        let trimmed = line.trim_start_matches(' ');
        let digits = trimmed.bytes().take_while(u8::is_ascii_digit).count();
        let rest = trimmed[digits..].strip_prefix('\t')?;
        if digits == 0 {
            return None;
        }
        any = true;
        stripped.push(rest.to_owned());
    }
    any.then(|| stripped.join("\n"))
}

/// Replace `old` exactly; `None` when it does not occur.
fn exact(
    text: &str,
    old: &str,
    new: &str,
    replace_all: bool,
    note: Option<&'static str>,
) -> Result<Option<Applied>, Failure> {
    let starts: Vec<usize> = text.match_indices(old).map(|(at, _)| at).collect();
    match starts.len() {
        0 => Ok(None),
        1 => Ok(Some(Applied {
            text: text.replacen(old, new, 1),
            count: 1,
            note,
        })),
        count if replace_all => Ok(Some(Applied {
            text: text.replace(old, new),
            count,
            note,
        })),
        count => Err(Failure::Ambiguous {
            count,
            lines: starts.iter().map(|at| line_of(text, *at)).collect(),
        }),
    }
}

/// The 1-based line a byte offset falls on.
fn line_of(text: &str, at: usize) -> usize {
    text[..at].bytes().filter(|byte| *byte == b'\n').count() + 1
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Loose {
    TrailingSpace,
    Indentation,
}

impl Loose {
    fn key(self, line: &str) -> &str {
        match self {
            Self::TrailingSpace => line.trim_end(),
            Self::Indentation => line.trim(),
        }
    }

    fn note(self) -> &'static str {
        match self {
            Self::TrailingSpace => "matched ignoring trailing whitespace",
            Self::Indentation => "matched ignoring indentation; the replacement was re-indented",
        }
    }
}

/// One line of the file with the byte range it covers, ending included.
struct Line<'a> {
    body: &'a str,
    start: usize,
    end: usize,
}

fn lines_of(text: &str) -> Vec<Line<'_>> {
    let mut lines = Vec::new();
    let mut start = 0;
    for piece in text.split_inclusive('\n') {
        let end = start + piece.len();
        let body = piece.trim_end_matches('\n').trim_end_matches('\r');
        lines.push(Line { body, start, end });
        start = end;
    }
    lines
}

/// Match `old` against whole lines of `text` under a looser comparison.
fn by_lines(text: &str, edit: &Edit, tier: Loose) -> Result<Option<Applied>, Failure> {
    let old_lines: Vec<&str> = edit
        .old
        .trim_end_matches('\n')
        .split('\n')
        .map(|line| line.trim_end_matches('\r'))
        .collect();
    if old_lines.iter().all(|line| line.trim().is_empty()) {
        return Ok(None);
    }
    let file = lines_of(text);
    if old_lines.len() > file.len() {
        return Ok(None);
    }
    let keys: Vec<&str> = old_lines.iter().map(|line| tier.key(line)).collect();
    let mut found = Vec::new();
    let mut at = 0;
    while at + keys.len() <= file.len() {
        let window = &file[at..at + keys.len()];
        if window
            .iter()
            .zip(&keys)
            .all(|(line, key)| tier.key(line.body) == *key)
        {
            found.push(at);
            at += keys.len();
        } else {
            at += 1;
        }
    }
    match found.len() {
        0 => return Ok(None),
        1 => {}
        _ if edit.replace_all => {}
        count => {
            return Err(Failure::Ambiguous {
                count,
                lines: found.iter().map(|at| at + 1).collect(),
            });
        }
    }

    let newline = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let mut out = String::with_capacity(text.len() + edit.new.len());
    let mut cursor = 0;
    for &first in &found {
        let window = &file[first..first + keys.len()];
        let start = window[0].start;
        let last = &window[window.len() - 1];
        // Keep the matched block's own final line ending.
        let ending = &text[last.start + last.body.len()..last.end];
        out.push_str(&text[cursor..start]);
        let replacement = match tier {
            Loose::TrailingSpace => edit.new.clone(),
            Loose::Indentation => reindent(&edit.new, &old_lines, window),
        };
        let replacement = replacement.trim_end_matches('\n').trim_end_matches('\r');
        let replacement = replacement.replace("\r\n", "\n").replace('\n', newline);
        out.push_str(&replacement);
        if !replacement.is_empty() || ending.is_empty() {
            out.push_str(ending);
        }
        cursor = last.end;
    }
    out.push_str(&text[cursor..]);
    Ok(Some(Applied {
        text: out,
        count: found.len(),
        note: Some(tier.note()),
    }))
}

/// Shift `new` by the indentation difference between `old` and the file.
fn reindent(new: &str, old_lines: &[&str], window: &[Line<'_>]) -> String {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let Some((old_line, file_line)) = old_lines
        .iter()
        .zip(window)
        .find(|(old, _)| !old.trim().is_empty())
    else {
        return new.to_owned();
    };
    let from = &old_line[..indent(old_line)];
    let to = &file_line.body[..indent(file_line.body)];
    new.split('\n')
        .map(|line| {
            if line.trim().is_empty() {
                line.to_owned()
            } else if let Some(rest) = line.strip_prefix(from) {
                format!("{to}{rest}")
            } else {
                format!("{to}{}", line.trim_start())
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Where the file holds text most like `old`, as a hint for the next try.
fn closest(text: &str, old: &str) -> String {
    const MAX_FILE_LINES: usize = 50_000;
    const MAX_OLD_LINES: usize = 60;

    let file = lines_of(text);
    let wanted: Vec<&str> = old.lines().map(str::trim).take(MAX_OLD_LINES).collect();
    let meaningful = wanted.iter().filter(|line| !line.is_empty()).count();
    if meaningful == 0 || file.is_empty() || file.len() > MAX_FILE_LINES {
        return String::new();
    }
    let mut best = (0usize, 0usize);
    for start in 0..file.len() {
        let score = wanted
            .iter()
            .zip(&file[start..])
            .filter(|(want, line)| !want.is_empty() && line.body.trim() == **want)
            .count();
        if score > best.0 {
            best = (score, start);
        }
    }
    if best.0 == 0 {
        return "; no line of it appears in the file, so read the file again before editing"
            .to_owned();
    }
    let first = best.1 + 1;
    let last = (best.1 + wanted.len()).min(file.len());
    format!(
        "; the closest text is at lines {first}-{last} ({} of {meaningful} lines match), \
         so read those lines and copy them exactly",
        best.0
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(old: &str, new: &str) -> Edit {
        Edit {
            old: old.to_owned(),
            new: new.to_owned(),
            replace_all: false,
        }
    }

    #[test]
    fn an_exact_match_is_replaced_without_a_note() {
        let applied = apply("a\nb\nc\n", &edit("b", "B")).expect("applies");
        assert_eq!(applied.text, "a\nB\nc\n");
        assert_eq!(applied.note, None);
    }

    #[test]
    fn an_lf_edit_lands_in_a_crlf_file_with_crlf_endings() {
        let applied =
            apply("one\r\ntwo\r\nthree\r\n", &edit("one\ntwo", "uno\ndos")).expect("applies");
        assert_eq!(applied.text, "uno\r\ndos\r\nthree\r\n");
        assert_eq!(applied.note, Some("matched with CRLF line endings"));
    }

    #[test]
    fn trailing_whitespace_does_not_block_a_match() {
        let applied = apply(
            "fn a() {  \n    x();\n}\n",
            &edit("fn a() {\n    x();", "fn a() {\n    y();"),
        )
        .expect("applies");
        assert_eq!(applied.text, "fn a() {\n    y();\n}\n");
        assert_eq!(applied.note, Some("matched ignoring trailing whitespace"));
    }

    #[test]
    fn indentation_is_matched_loosely_and_the_replacement_follows_the_file() {
        let file = "impl A {\n        fn f() {\n            old();\n        }\n}\n";
        let applied = apply(
            file,
            &edit("fn f() {\n    old();\n}", "fn f() {\n    new();\n}"),
        )
        .expect("applies");
        assert_eq!(
            applied.text,
            "impl A {\n        fn f() {\n            new();\n        }\n}\n"
        );
        assert!(
            applied
                .note
                .is_some_and(|note| note.contains("indentation"))
        );
    }

    #[test]
    fn a_loose_match_that_is_not_unique_is_refused_with_line_numbers() {
        let file = "  x = 1\n\n    x = 1\n";
        match apply(file, &edit("x = 1", "x = 2")) {
            Err(Failure::Ambiguous { count, lines }) => {
                assert_eq!(count, 2);
                assert_eq!(lines, vec![1, 3]);
            }
            other => panic!("expected ambiguity, got {other:?}"),
        }
    }

    #[test]
    fn a_miss_points_at_the_closest_lines() {
        let file = "a\nlet total = 1;\nlet count = 2;\nz\n";
        match apply(file, &edit("let total = 1;\nlet count = 3;", "x")) {
            Err(Failure::NoMatch { hint }) => {
                assert!(hint.contains("lines 2-3"), "{hint}");
                assert!(hint.contains("1 of 2"), "{hint}");
            }
            other => panic!("expected a miss, got {other:?}"),
        }
        match apply(file, &edit("nothing like it", "x")) {
            Err(Failure::NoMatch { hint }) => assert!(hint.contains("read the file again")),
            other => panic!("expected a miss, got {other:?}"),
        }
    }

    #[test]
    fn deleting_lines_through_a_loose_match_removes_their_endings() {
        let applied = apply("keep\ndrop  \nkeep2\n", &edit("drop\n", "")).expect("applies");
        assert_eq!(applied.text, "keep\nkeep2\n");
    }

    #[test]
    fn line_numbers_copied_from_read_file_are_removed() {
        let file = "fn a() {\n    x();\n}\n";
        let applied = apply(file, &edit("     2\t    x();", "     2\t    y();")).expect("applies");
        assert_eq!(applied.text, "fn a() {\n    y();\n}\n");
        assert_eq!(
            applied.note,
            Some("matched after removing read_file line numbers")
        );
        assert_eq!(strip_line_numbers("no numbers here"), None);
        assert_eq!(strip_line_numbers("12\tok\n13\t"), Some("ok\n".to_owned()));
    }

    #[test]
    fn several_edits_parse_from_the_arguments() {
        let parsed = edits(&json!({
            "file_path": "a",
            "old_string": "1",
            "new_string": "2",
            "edits": [{"old_string": "3", "new_string": "4", "replace_all": true}]
        }))
        .expect("parses");
        assert_eq!(parsed.len(), 2);
        assert!(parsed[1].replace_all);
        let error = edits(&json!({
            "old_string": "1", "new_string": "2", "edits": [{"old_string": ""}]
        }))
        .expect_err("refused");
        assert!(error.to_string().contains("edits[0]"), "{error}");
    }
}
