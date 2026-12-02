use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use niki_provider::{Image, ImageError, MediaType};
use serde_json::{Value, json};

use crate::output::{MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES};
use crate::{Tool, ToolContext, ToolError, ToolOutput, args, io_error};

/// Read a text file, one output line per file line.
pub struct ReadFile;

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Read a text file from the workspace, or look at an image it names. \
         Lines come back numbered as `<number><TAB><text>`; the number is not \
         part of the file. Use offset and limit to page a large file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "File path relative to the workspace root."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "1-based line to start at. Defaults to 1."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of lines to return."
                }
            },
            "required": ["file_path"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let path = args::required_str_any(&args, &["file_path", "path"])?;
        let offset = u64::from(args::optional_u32(&args, "offset")?.unwrap_or(1).max(1));
        let limit =
            args::optional_u32(&args, "limit")?.and_then(|limit| usize::try_from(limit).ok());

        let resolved = ctx.resolve(path)?;
        // A screenshot is not text. Sniff the header before a binary file is
        // read line by line and turned into replacement characters.
        if let Some(media_type) = sniff(&resolved) {
            return Ok(image_output(&resolved, media_type));
        }
        let file = File::open(&resolved).map_err(|source| io_error(&resolved, source))?;
        let page = read_page(BufReader::new(file), offset, limit)
            .map_err(|source| io_error(&resolved, source))?;
        Ok(page.into_output())
    }
}

/// Longest line kept whole; the rest of a longer one is cut with a note.
const MAX_LINE_BYTES: usize = 2_000;
/// Room left under the byte cap for the closing note.
const FOOTER_ROOM: usize = 256;
/// Bytes read past the page to count the file's lines before giving up.
const COUNT_LIMIT: u64 = crate::MAX_LOADED_FILE_BYTES;

/// One page of a text file, numbered, plus what lies beyond it.
struct Page {
    text: String,
    offset: u64,
    /// The last line shown, or zero when none was.
    last: u64,
    /// Lines in the file, when they were counted to the end.
    total: Option<u64>,
    /// Whether a cap, not the caller's `limit`, ended the page.
    capped: bool,
}

/// Read lines `offset..` (1-based), at most `limit` of them, numbered the way
/// `cat -n` numbers them so the model can cite and page by line.
fn read_page(mut reader: impl BufRead, offset: u64, limit: Option<usize>) -> io::Result<Page> {
    // Two lines stay free under the line cap for the closing note.
    let page_lines = MAX_OUTPUT_LINES - 2;
    let max_lines = limit.map_or(page_lines, |limit| limit.clamp(1, page_lines));
    let budget = MAX_OUTPUT_BYTES - FOOTER_ROOM;
    let mut buffer = Vec::new();
    let mut text = String::new();
    let mut line_number = 0u64;
    let mut emitted = 0usize;
    let mut last = 0u64;
    let mut full = false;
    let mut capped = false;
    let mut counted = 0u64;
    let mut total = None;

    loop {
        buffer.clear();
        let read = reader.read_until(b'\n', &mut buffer)?;
        if read == 0 {
            total = Some(line_number);
            break;
        }
        line_number += 1;
        if line_number < offset {
            continue;
        }
        if full {
            counted += read as u64;
            if counted > COUNT_LIMIT {
                break;
            }
            continue;
        }
        let decoded = String::from_utf8_lossy(&buffer);
        let line = decoded.trim_end_matches('\n').trim_end_matches('\r');
        let entry = if line.len() > MAX_LINE_BYTES {
            let cut = floor_char_boundary(line, MAX_LINE_BYTES);
            format!(
                "{line_number:>6}\t{} … [line cut at {MAX_LINE_BYTES} of {} bytes]\n",
                &line[..cut],
                line.len()
            )
        } else {
            format!("{line_number:>6}\t{line}\n")
        };
        if text.len() + entry.len() > budget {
            full = true;
            capped = true;
            counted += read as u64;
            continue;
        }
        text.push_str(&entry);
        emitted += 1;
        last = line_number;
        if emitted == max_lines {
            full = true;
            capped = limit.is_none_or(|limit| limit > page_lines);
        }
    }
    Ok(Page {
        text,
        offset,
        last,
        total,
        capped,
    })
}

impl Page {
    fn into_output(self) -> ToolOutput {
        let Self {
            mut text,
            offset,
            last,
            total,
            capped,
        } = self;
        if last == 0 {
            let message = match total {
                Some(0) => "(empty file)".to_owned(),
                Some(total) => format!(
                    "(offset {offset} is past the end; the file has {total} line{})",
                    if total == 1 { "" } else { "s" }
                ),
                None => "(nothing to show at this offset)".to_owned(),
            };
            return ToolOutput::new(message);
        }
        let more = total.is_none_or(|total| last < total);
        if more {
            let of = total.map_or_else(|| "more".to_owned(), |total| total.to_string());
            text.push_str(&format!(
                "\n[showed lines {offset}-{last} of {of}; continue with offset={}]",
                last + 1
            ));
        }
        let mut output = ToolOutput::new(text);
        output.truncated = capped && more;
        output
    }
}

/// The last character boundary at or before `index`.
fn floor_char_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

/// The image type a file's first bytes declare, when they declare one.
fn sniff(path: &Path) -> Option<MediaType> {
    let mut file = File::open(path).ok()?;
    let mut head = [0u8; 16];
    let read = file.read(&mut head).ok()?;
    MediaType::from_magic(&head[..read])
}

/// Read an image file and hand it back with one line naming it.
fn image_output(path: &Path, media_type: MediaType) -> ToolOutput {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let data = match std::fs::read(path) {
        Ok(data) => data,
        Err(error) => return ToolOutput::new(format!("{name}: {error}")),
    };
    match Image::from_bytes(name.clone(), data) {
        Ok(image) => ToolOutput::with_images(
            format!(
                "{name}  {}×{} {}  (image attached for you to look at)",
                image.width,
                image.height,
                media_type.extension()
            ),
            vec![image],
        ),
        Err(ImageError::TooLarge(_, bytes)) => {
            ToolOutput::new(format!("{name}: {bytes} bytes is over the 5 MB image cap"))
        }
        Err(error) => ToolOutput::new(format!("{name}: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(text: &str, offset: u64, limit: Option<usize>) -> ToolOutput {
        read_page(text.as_bytes(), offset, limit)
            .expect("reads")
            .into_output()
    }

    #[test]
    fn lines_are_numbered_and_crlf_is_dropped() {
        let output = page("one\r\ntwo\n", 1, None);
        assert_eq!(output.text, "     1\tone\n     2\ttwo\n");
        assert!(!output.truncated);
    }

    #[test]
    fn a_limited_page_says_where_to_continue() {
        let output = page("a\nb\nc\nd\n", 2, Some(2));
        assert_eq!(
            output.text,
            "     2\tb\n     3\tc\n\n[showed lines 2-3 of 4; continue with offset=4]"
        );
        assert!(!output.truncated, "the caller asked for the limit");
    }

    #[test]
    fn empty_files_and_offsets_past_the_end_are_named() {
        assert_eq!(page("", 1, None).text, "(empty file)");
        assert_eq!(
            page("a\nb\n", 9, None).text,
            "(offset 9 is past the end; the file has 2 lines)"
        );
    }

    #[test]
    fn a_long_line_is_cut_with_a_note() {
        let long = "x".repeat(MAX_LINE_BYTES + 10);
        let output = page(&long, 1, None);
        assert!(output.text.contains(&format!(
            "[line cut at {MAX_LINE_BYTES} of {} bytes]",
            MAX_LINE_BYTES + 10
        )));
    }

    #[test]
    fn a_last_line_without_a_newline_is_still_read() {
        assert_eq!(page("a\nb", 1, None).text, "     1\ta\n     2\tb\n");
    }
}
