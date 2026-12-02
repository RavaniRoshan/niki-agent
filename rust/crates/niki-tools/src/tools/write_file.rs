use std::fs;

use serde_json::{Value, json};

use crate::{FileMutation, Tool, ToolContext, ToolError, ToolOutput, args, io_error};

/// Write a text file, creating parent directories as needed.
pub struct WriteFile;

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn auto_allows_workspace_write(&self) -> bool {
        true
    }

    fn description(&self) -> &str {
        "Write a text file in the workspace, creating parent directories. Overwrites an existing file."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "file_path": {
                    "type": "string",
                    "description": "File path relative to the workspace root."
                },
                "content": {
                    "type": "string",
                    "description": "Complete new contents of the file."
                }
            },
            "required": ["file_path", "content"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let path = args::required_str_any(&args, &["file_path", "path"])?;
        let content = args::required_str(&args, "content")?;

        let resolved = ctx.resolve(path)?;
        if let Some(parent) = resolved.parent() {
            fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
        }
        // Read before writing: the digest is what a later restore compares
        // against, and the bytes are gone once the write lands.
        let before = fs::read(&resolved).ok();
        fs::write(&resolved, content).map_err(|source| io_error(&resolved, source))?;

        let mutation = FileMutation::new(&resolved, before.as_deref(), Some(content.as_bytes()));
        Ok(ToolOutput::new(format!("Updated file {path}")).with_mutations(vec![mutation]))
    }
}
