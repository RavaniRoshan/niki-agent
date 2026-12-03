use std::fs;
use std::time::SystemTime;

use globset::{Glob as GlobPattern, GlobMatcher};
use serde_json::{Value, json};

use crate::output::{MAX_OUTPUT_BYTES, MAX_OUTPUT_LINES};
use crate::{Tool, ToolContext, ToolError, ToolOutput, args, io_error, walk};

/// Find files whose path relative to the root matches a glob.
pub struct Glob;

impl Tool for Glob {
    fn name(&self) -> &str {
        "glob"
    }

    fn parallel_safe(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Find workspace files by glob pattern, honouring .gitignore. Paths are relative \
         to the workspace root and sorted by name, or newest first with sort=modified."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob matched against paths relative to the workspace root, for example `**/*.rs`."
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search below, relative to the workspace root. Defaults to the root."
                },
                "sort": {
                    "type": "string",
                    "enum": ["name", "modified"],
                    "description": "name (default) or modified, newest first."
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let pattern = args::required_str(&args, "pattern")?;
        let requested = args::optional_str(&args, "path")?.unwrap_or(".");
        let by_modified = match args::optional_str(&args, "sort")? {
            None | Some("name") => false,
            Some("modified") => true,
            Some(other) => {
                return Err(ToolError::InvalidArguments(format!(
                    "sort `{other}` is not one of name, modified"
                )));
            }
        };
        let matcher = compile(pattern)?;

        let start = ctx.resolve(requested)?;
        if !fs::metadata(&start)
            .map_err(|source| io_error(&start, source))?
            .is_dir()
        {
            return Err(ToolError::InvalidArguments(format!(
                "`{requested}` is not a directory"
            )));
        }
        let ctx = ctx.clone();
        let matches = tokio::task::spawn_blocking(move || {
            let files = walk::files(&ctx.root, &start)?;
            let mut found: Vec<(String, Option<SystemTime>)> = files
                .iter()
                .map(|file| (file, ctx.relative(file)))
                .filter(|(_, relative)| matcher.is_match(relative))
                .map(|(file, relative)| {
                    let modified = by_modified
                        .then(|| fs::metadata(file).and_then(|meta| meta.modified()).ok())
                        .flatten();
                    (relative, modified)
                })
                .collect();
            if by_modified {
                found.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            }
            Ok::<_, ToolError>(found)
        })
        .await
        .map_err(|error| ToolError::InvalidArguments(format!("the search stopped: {error}")))??;

        if matches.is_empty() {
            return Ok(ToolOutput::new(format!("no files match `{pattern}`")));
        }
        let total = matches.len();
        let mut shown = Vec::new();
        let mut bytes = 0usize;
        for (relative, _) in matches {
            if bytes + relative.len() + 1 > MAX_OUTPUT_BYTES - 256
                || shown.len() >= MAX_OUTPUT_LINES - 2
            {
                break;
            }
            bytes += relative.len() + 1;
            shown.push(relative);
        }
        let mut text = shown.join("\n");
        let cut = shown.len() < total;
        if cut {
            text.push_str(&format!(
                "\n\n[showed {} of {total} files; narrow the pattern or `path`]",
                shown.len()
            ));
        }
        let mut output = ToolOutput::new(text);
        output.truncated |= cut;
        Ok(output)
    }
}

fn compile(pattern: &str) -> Result<GlobMatcher, ToolError> {
    GlobPattern::new(pattern)
        .map(|glob| glob.compile_matcher())
        .map_err(|error| ToolError::Glob {
            pattern: pattern.to_owned(),
            message: error.to_string(),
        })
}
