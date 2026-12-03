use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::{
    BACKGROUND_LOG_LIMIT, CapturedLogs, CommandOutcome, MAX_OUTPUT_BYTES, Tool, ToolContext,
    ToolError, ToolOutput, args, io_error,
};

/// Wall-clock limit for one shell call.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(120);

/// Bytes kept from each stream before the rest is drained and noted.
///
/// A command can print without limit — `yes`, `cat /dev/zero`, a test runner
/// in a loop — so the reader keeps a bounded prefix and discards the rest
/// instead of buffering the whole stream in memory.
const CAPTURE_LIMIT: usize = MAX_OUTPUT_BYTES;

/// Run a command with the platform shell ([`niki_exec::SHELL`]), reporting the
/// exit code and both streams.
pub struct Shell {
    timeout: Duration,
}

impl Shell {
    /// A shell tool with the default 120 s timeout.
    #[must_use]
    pub fn new() -> Self {
        Self {
            timeout: DEFAULT_TIMEOUT,
        }
    }

    /// A shell tool with a different timeout, for tests and callers that set
    /// their own budget.
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl Default for Shell {
    fn default() -> Self {
        Self::new()
    }
}

impl Tool for Shell {
    fn name(&self) -> &str {
        "shell"
    }

    fn description(&self) -> &str {
        #[cfg(windows)]
        {
            "Run a shell command in the workspace with cmd.exe /d /s /c. Returns the exit code, stdout and stderr. With `background: true` it starts the command and returns at once; /ps lists it and /stop ends it."
        }
        #[cfg(not(windows))]
        {
            "Run a shell command in the workspace with /bin/sh -c. Returns the exit code, stdout and stderr. With `background: true` it starts the command and returns at once; /ps lists it and /stop ends it."
        }
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": format!("Command line passed to {}.", niki_exec::SHELL)
                },
                "cwd": {
                    "type": "string",
                    "description": "Working directory relative to the workspace root. Defaults to the root."
                },
                "background": {
                    "type": "boolean",
                    "default": false,
                    "description": "Start the command and return immediately instead of waiting for it. The person can list it with /ps and end it with /stop; a headless run refuses this."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    async fn run(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        let command = args::required_str(&args, "command")?;
        let cwd = ctx.resolve(args::optional_str(&args, "cwd")?.unwrap_or("."))?;
        if args::optional_bool(&args, "background")?.unwrap_or(false) {
            return start_background(command, cwd, ctx);
        }

        let started = Instant::now();
        let mut line = niki_exec::shell_command_for(ctx.sandbox, command, &cwd, &ctx.root)
            .map_err(|error| ToolError::Sandbox(error.to_string()))?;
        niki_exec::own_process_group(&mut line);
        let mut child = tokio::process::Command::from(line)
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|source| io_error(&cwd, source))?;
        // A timeout or a cancelled turn returns while this guard is alive, so
        // the command's whole group ends, not only the `/bin/sh` that fronts it.
        let mut tree = child.id().map(niki_exec::KillTree::new);

        let stdout_pipe = child.stdout.take().expect("stdout is piped");
        let stderr_pipe = child.stderr.take().expect("stderr is piped");
        let stdout_reader = tokio::spawn(read_capped(stdout_pipe));
        let stderr_reader = tokio::spawn(read_capped(stderr_pipe));

        let status = match tokio::time::timeout(self.timeout, child.wait()).await {
            Ok(Ok(status)) => {
                if let Some(tree) = tree.as_mut() {
                    tree.disarm();
                }
                status
            }
            Ok(Err(source)) => {
                stdout_reader.abort();
                stderr_reader.abort();
                return Err(io_error(&cwd, source));
            }
            Err(_) => {
                stdout_reader.abort();
                stderr_reader.abort();
                let _ = child.start_kill();
                return Err(ToolError::Timeout {
                    command: command.to_owned(),
                    timeout: self.timeout,
                });
            }
        };

        let (stdout, stdout_cut) = stdout_reader.await.unwrap_or_else(|_| (Vec::new(), false));
        let (stderr, stderr_cut) = stderr_reader.await.unwrap_or_else(|_| (Vec::new(), false));

        let stdout_truncated = stdout_cut;
        let stderr_truncated = stderr_cut;
        let exit_code = status.code();
        let status = exit_code.map_or_else(|| "signal".to_owned(), |code| code.to_string());
        let mut text = format!(
            "exit_code: {status}\n{}\n",
            stream_header("stdout", stdout_cut)
        );
        push_stream(&mut text, &String::from_utf8_lossy(&stdout));
        text.push_str(&format!("{}\n", stream_header("stderr", stderr_cut)));
        push_stream(&mut text, &String::from_utf8_lossy(&stderr));

        let outcome = CommandOutcome {
            command: command.to_owned(),
            cwd,
            exit_code,
            duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            stdout_bytes: u64::try_from(stdout.len()).unwrap_or(u64::MAX),
            stderr_bytes: u64::try_from(stderr.len()).unwrap_or(u64::MAX),
            stdout_truncated,
            stderr_truncated,
        };
        Ok(ToolOutput::new(text).with_execution(outcome))
    }
}

/// Drain one pipe of a background process into its bounded tail.
async fn pump(mut reader: impl AsyncRead + Unpin, logs: Arc<CapturedLogs>, stderr: bool) {
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) if stderr => logs.push_stderr(&buffer[..read]),
            Ok(read) => logs.push_stdout(&buffer[..read]),
        }
    }
}

/// Read `reader` to the end, keeping at most [`CAPTURE_LIMIT`] bytes.
async fn read_capped(mut reader: impl AsyncRead + Unpin) -> (Vec<u8>, bool) {
    let mut kept = Vec::new();
    let mut cut = false;
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                let room = CAPTURE_LIMIT.saturating_sub(kept.len());
                let take = room.min(read);
                kept.extend_from_slice(&buffer[..take]);
                if take < read {
                    cut = true;
                }
            }
        }
    }
    (kept, cut)
}

/// The line that opens a captured stream, naming the cap when it was hit.
fn stream_header(name: &str, cut: bool) -> String {
    if cut {
        format!("--- {name} (truncated, first {CAPTURE_LIMIT} bytes) ---")
    } else {
        format!("--- {name} ---")
    }
}

fn push_stream(text: &mut String, stream: &str) {
    text.push_str(stream);
    if !text.ends_with('\n') {
        text.push('\n');
    }
}

/// Start `command` without waiting, handing the child to the session registry.
///
/// Output is drained into a bounded tail: a background command has no turn to
/// return it to, and inheriting the terminal would draw over the screen, but a
/// check pane can still show the newest bytes. The exit status and the tails
/// are read from the registry when someone lists or stops it.
fn start_background(
    command: &str,
    cwd: std::path::PathBuf,
    ctx: &ToolContext,
) -> Result<ToolOutput, ToolError> {
    let Some(processes) = ctx.processes.as_ref() else {
        return Err(ToolError::InvalidArguments(
            "`background` needs the interactive app, which lists and stops background work; \
             run the command in the foreground"
                .to_owned(),
        ));
    };
    let mut line = niki_exec::shell_command_for(ctx.sandbox, command, &cwd, &ctx.root)
        .map_err(|error| ToolError::Sandbox(error.to_string()))?;
    niki_exec::own_process_group(&mut line);
    let mut child = tokio::process::Command::from(line)
        .current_dir(&cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|source| io_error(&cwd, source))?;
    let logs = Arc::new(CapturedLogs::new(BACKGROUND_LOG_LIMIT));
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(pump(stdout, Arc::clone(&logs), false));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(pump(stderr, Arc::clone(&logs), true));
    }
    let pid = child
        .id()
        .map_or_else(|| "unknown".to_owned(), |pid| pid.to_string());
    let id = processes.register(command.to_owned(), cwd, child, logs);
    Ok(ToolOutput::new(format!(
        "started background process {id} (pid {pid}): {command}\n\
         follow it with /ps and end it with /stop {id}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_stream_under_the_limit_is_kept_whole() {
        let data = vec![b'a'; 100];
        let (kept, cut) = read_capped(&data[..]).await;
        assert_eq!(kept, data);
        assert!(!cut);
    }

    #[tokio::test]
    async fn a_flood_is_cut_at_the_limit_and_never_buffered_whole() {
        let data = vec![b'a'; CAPTURE_LIMIT * 32];
        let (kept, cut) = read_capped(&data[..]).await;
        assert_eq!(kept.len(), CAPTURE_LIMIT);
        assert!(cut);
    }

    #[tokio::test]
    async fn an_empty_stream_is_kept_and_not_marked() {
        let (kept, cut) = read_capped(&b""[..]).await;
        assert!(kept.is_empty());
        assert!(!cut);
    }
}
