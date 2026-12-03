use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

use globset::{Glob as GlobPattern, GlobMatcher};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};

use crate::output::{MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES};
use crate::{Tool, ToolContext, ToolError, ToolOutput, args, io_error, walk};

/// Longest matched line kept whole; minified files would flood the context.
const MAX_LINE_BYTES: usize = 500;
/// Most context lines asked for on each side of a match.
const MAX_CONTEXT: u32 = 10;
/// Room left under the caps for the closing note.
const BUDGET_BYTES: usize = MAX_OUTPUT_BYTES - 256;
const BUDGET_LINES: usize = MAX_OUTPUT_LINES - 2;

/// Search the workspace with a regular expression.
pub struct Grep;

/// What the search returns per file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// `path:line:text`, with `path-line-text` context rows.
    Content,
    /// One path per file with a match.
    Files,
    /// `path:count` per file with a match.
    Count,
}

impl Mode {
    fn parse(value: Option<&str>) -> Result<Self, ToolError> {
        match value {
            None | Some("content") => Ok(Self::Content),
            Some("files_with_matches" | "files") => Ok(Self::Files),
            Some("count") => Ok(Self::Count),
            Some(other) => Err(ToolError::InvalidArguments(format!(
                "output_mode `{other}` is not one of content, files_with_matches, count"
            ))),
        }
    }
}

/// Everything one search needs, owned so it can move to worker threads.
struct Search {
    regex: Regex,
    mode: Mode,
    context: usize,
}

impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Search workspace files with a regular expression, honouring .gitignore. \
         Returns path:line:text for each match (context rows use path-line-text), \
         or matching paths, or per-file counts."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Regular expression (Rust syntax) matched against each line."
                },
                "path": {
                    "type": "string",
                    "description": "File or directory to search, relative to the workspace root. Defaults to the root."
                },
                "glob": {
                    "type": "string",
                    "description": "Glob filter on relative paths, for example `**/*.rs`. A pattern without `/` matches file names at any depth."
                },
                "case_insensitive": {
                    "type": "boolean",
                    "description": "Match regardless of case."
                },
                "context": {
                    "type": "integer",
                    "description": format!(
                        "Lines of context to show before and after each match, at most {MAX_CONTEXT}."
                    )
                },
                "output_mode": {
                    "type": "string",
                    "enum": ["content", "files_with_matches", "count"],
                    "description": "content (default), files_with_matches, or count."
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let pattern = args::required_str(&args, "pattern")?;
        let requested = args::optional_str(&args, "path")?.unwrap_or(".");
        let glob_pattern = args::optional_str(&args, "glob")?;
        let case_insensitive = args::optional_bool(&args, "case_insensitive")?.unwrap_or(false);
        let context = args::optional_u32(&args, "context")?
            .unwrap_or(0)
            .min(MAX_CONTEXT);
        let mode = Mode::parse(args::optional_str(&args, "output_mode")?)?;

        let regex = RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .build()
            .map_err(|error| ToolError::Regex {
                pattern: pattern.to_owned(),
                message: error.to_string(),
            })?;
        let matcher = match glob_pattern {
            Some(glob) => Some(compile_glob(glob)?),
            None => None,
        };

        let resolved = ctx.resolve(requested)?;
        let metadata = fs::metadata(&resolved).map_err(|source| io_error(&resolved, source))?;
        if !metadata.is_dir() && !metadata.is_file() {
            return Err(ToolError::InvalidArguments(format!(
                "`{requested}` is neither a file nor a directory"
            )));
        }
        let search = Search {
            regex,
            mode,
            context: context as usize,
        };
        let shown_pattern = pattern.to_owned();
        let ctx = ctx.clone();
        // The walk and the reads are blocking file-system work.
        let outcome = tokio::task::spawn_blocking(move || {
            let files = if metadata.is_dir() {
                walk::files(&ctx.root, &resolved)?
            } else {
                vec![resolved]
            };
            let files: Vec<(PathBuf, String)> = files
                .into_iter()
                .map(|file| {
                    let relative = ctx.relative(&file);
                    (file, relative)
                })
                .filter(|(_, relative)| {
                    matcher
                        .as_ref()
                        .is_none_or(|matcher| matcher.is_match(relative))
                })
                .collect();
            Ok::<_, ToolError>(search.run(&files))
        })
        .await
        .map_err(|error| ToolError::InvalidArguments(format!("the search stopped: {error}")))??;

        Ok(outcome.into_output(&shown_pattern))
    }
}

/// What a finished search found.
struct Outcome {
    rows: Vec<String>,
    files: usize,
    stopped: bool,
}

impl Outcome {
    fn into_output(self, pattern: &str) -> ToolOutput {
        if self.rows.is_empty() {
            return ToolOutput::new(format!("no matches for `{pattern}`"));
        }
        let mut text = self.rows.join("\n");
        if self.stopped {
            text.push_str(&format!(
                "\n\n[results stopped at the output cap after {} file{}; narrow `path`, `glob` or the pattern]",
                self.files,
                if self.files == 1 { "" } else { "s" }
            ));
        }
        let mut output = ToolOutput::new(text);
        output.truncated |= self.stopped;
        output
    }
}

impl Search {
    /// Search `files` in order on a few threads; the output keeps file order.
    fn run(&self, files: &[(PathBuf, String)]) -> Outcome {
        let workers = std::thread::available_parallelism()
            .map_or(1, std::num::NonZeroUsize::get)
            .clamp(1, 8)
            .min(files.len().max(1));
        let next = AtomicUsize::new(0);
        let found_bytes = AtomicUsize::new(0);
        let full = AtomicBool::new(false);
        let (sender, receiver) = mpsc::channel::<(usize, Vec<String>)>();

        std::thread::scope(|scope| {
            for _ in 0..workers {
                let sender = sender.clone();
                let (next, found_bytes, full) = (&next, &found_bytes, &full);
                scope.spawn(move || {
                    // Indexes are taken in order, so when the cap is reached
                    // every earlier file has been or is being searched and the
                    // kept prefix is the same on every run.
                    while !full.load(Ordering::Relaxed) {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some((path, relative)) = files.get(index) else {
                            break;
                        };
                        let rows = self.file(path, relative);
                        if rows.is_empty() {
                            continue;
                        }
                        let bytes: usize = rows.iter().map(|row| row.len() + 1).sum();
                        if found_bytes.fetch_add(bytes, Ordering::Relaxed) + bytes > BUDGET_BYTES {
                            full.store(true, Ordering::Relaxed);
                        }
                        let _ = sender.send((index, rows));
                    }
                });
            }
        });
        drop(sender);

        let mut per_file: Vec<(usize, Vec<String>)> = receiver.into_iter().collect();
        per_file.sort_by_key(|(index, _)| *index);

        let mut rows = Vec::new();
        let mut bytes = 0usize;
        let mut kept_files = 0usize;
        let mut stopped = false;
        'files: for (_, file_rows) in per_file {
            if self.mode == Mode::Content && self.context > 0 && !rows.is_empty() {
                rows.push("--".to_owned());
            }
            kept_files += 1;
            for row in file_rows {
                if bytes + row.len() + 1 > BUDGET_BYTES || rows.len() >= BUDGET_LINES {
                    stopped = true;
                    break 'files;
                }
                bytes += row.len() + 1;
                rows.push(row);
            }
        }
        Outcome {
            rows,
            files: kept_files,
            stopped: stopped || full.load(Ordering::Relaxed),
        }
    }

    /// The rows one file contributes; an unreadable or binary file gives none.
    fn file(&self, path: &std::path::Path, relative: &str) -> Vec<String> {
        let Ok(metadata) = fs::metadata(path) else {
            return Vec::new();
        };
        if metadata.len() > crate::MAX_LOADED_FILE_BYTES {
            return Vec::new();
        }
        let Ok(contents) = fs::read(path) else {
            return Vec::new();
        };
        // NUL marks a binary file whose lines would only be noise to the model.
        if contents.contains(&0) {
            return Vec::new();
        }
        let text = String::from_utf8_lossy(&contents);
        if !self.regex.is_match(&text) {
            return Vec::new();
        }
        let lines: Vec<&str> = text
            .lines()
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect();
        let hits: Vec<usize> = lines
            .iter()
            .enumerate()
            .filter(|(_, line)| self.regex.is_match(line))
            .map(|(index, _)| index)
            .collect();
        if hits.is_empty() {
            return Vec::new();
        }
        match self.mode {
            Mode::Files => vec![relative.to_owned()],
            Mode::Count => vec![format!("{relative}:{}", hits.len())],
            Mode::Content => self.content_rows(relative, &lines, &hits),
        }
    }

    fn content_rows(&self, relative: &str, lines: &[&str], hits: &[usize]) -> Vec<String> {
        let mut rows = Vec::new();
        let mut shown_until: Option<usize> = None;
        for &hit in hits {
            let start = hit.saturating_sub(self.context);
            let end = (hit + self.context).min(lines.len() - 1);
            let from = match shown_until {
                Some(until) if until + 1 >= start => until + 1,
                Some(_) => {
                    rows.push("--".to_owned());
                    start
                }
                None => start,
            };
            if from > end {
                continue;
            }
            for (offset, line) in lines[from..=end].iter().enumerate() {
                let index = from + offset;
                let separator = if hits.binary_search(&index).is_ok() {
                    ':'
                } else {
                    '-'
                };
                rows.push(format!(
                    "{relative}{separator}{}{separator}{}",
                    index + 1,
                    clip(line)
                ));
            }
            shown_until = Some(shown_until.map_or(end, |until| until.max(end)));
        }
        rows
    }
}

/// A line cut to [`MAX_LINE_BYTES`], with the full length named.
fn clip(line: &str) -> String {
    if line.len() <= MAX_LINE_BYTES {
        return line.to_owned();
    }
    let mut cut = MAX_LINE_BYTES;
    while !line.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{} … [{} bytes]", &line[..cut], line.len())
}

/// A glob without `/` names a file at any depth, as `*.rs` does in git and
/// in most search tools.
fn compile_glob(pattern: &str) -> Result<GlobMatcher, ToolError> {
    let expanded = if pattern.contains('/') {
        pattern.to_owned()
    } else {
        format!("**/{pattern}")
    };
    GlobPattern::new(&expanded)
        .map(|glob| glob.compile_matcher())
        .map_err(|error| ToolError::Glob {
            pattern: pattern.to_owned(),
            message: error.to_string(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn search(mode: Mode, context: usize, pattern: &str) -> Search {
        Search {
            regex: Regex::new(pattern).expect("regex"),
            mode,
            context,
        }
    }

    #[test]
    fn context_rows_merge_overlapping_windows_and_separate_distant_ones() {
        let lines = ["a", "hit", "b", "hit", "c", "d", "e", "f", "hit"];
        let hits = [1, 3, 8];
        let rows = search(Mode::Content, 1, "hit").content_rows("f.rs", &lines, &hits);
        assert_eq!(
            rows,
            [
                "f.rs-1-a",
                "f.rs:2:hit",
                "f.rs-3-b",
                "f.rs:4:hit",
                "f.rs-5-c",
                "--",
                "f.rs-8-f",
                "f.rs:9:hit"
            ]
        );
    }

    #[test]
    fn a_hit_inside_an_earlier_window_adds_no_rows() {
        let lines = ["hit", "hit", "x"];
        let rows = search(Mode::Content, 2, "hit").content_rows("f", &lines, &[0, 1]);
        assert_eq!(rows, ["f:1:hit", "f:2:hit", "f-3-x"]);
    }

    #[test]
    fn a_long_line_is_clipped() {
        let long = "x".repeat(MAX_LINE_BYTES + 5);
        assert!(clip(&long).ends_with(&format!("[{} bytes]", MAX_LINE_BYTES + 5)));
        assert_eq!(clip("short"), "short");
    }

    #[test]
    fn modes_parse_and_a_bad_mode_is_named() {
        assert_eq!(Mode::parse(None).expect("default"), Mode::Content);
        assert_eq!(
            Mode::parse(Some("files_with_matches")).expect("files"),
            Mode::Files
        );
        assert_eq!(Mode::parse(Some("count")).expect("count"), Mode::Count);
        assert!(Mode::parse(Some("lines")).is_err());
    }

    #[test]
    fn a_bare_glob_matches_at_any_depth() {
        let matcher = compile_glob("*.rs").expect("glob");
        assert!(matcher.is_match("src/deep/a.rs"));
        assert!(matcher.is_match("a.rs"));
        let anchored = compile_glob("src/*.rs").expect("glob");
        assert!(!anchored.is_match("other/a.rs"));
    }
}
