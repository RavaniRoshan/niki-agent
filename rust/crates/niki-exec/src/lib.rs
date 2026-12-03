//! One place that decides which native shell runs a command line.
//!
//! The shell tool, the background-process registry and the hook runner all hand
//! a command line to the same platform shell, so what a person sees in the tool
//! description is what actually ran. Unix keeps `/bin/sh -c`. Windows uses
//! `cmd.exe /d /s /c` with the line passed raw, so cmd parses its own quoting
//! rather than receiving an escaped argument.

use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The shell a command line is handed to, as it can be shown to a person.
#[cfg(windows)]
pub const SHELL: &str = "cmd.exe /d /s /c";
/// The shell a command line is handed to, as it can be shown to a person.
#[cfg(not(windows))]
pub const SHELL: &str = "/bin/sh -c";

/// Which boundary a shell command runs inside.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Profile {
    /// The command runs as this process: the workspace boundary is policy,
    /// not a kernel boundary.
    #[default]
    Host,
    /// Linux only: a bubblewrap sandbox with the workspace writable, the rest
    /// of the filesystem read-only, a private `/tmp`, and no network.
    Restricted,
}

impl Profile {
    /// The word the status card, the approval view and `niki doctor` use.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Restricted => "restricted",
        }
    }

    /// Read `[execution].profile` or `--sandbox`. An unrecognised value falls
    /// back to [`Profile::Host`]; config validation rejects it earlier.
    #[must_use]
    pub fn from_value(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("restricted" | "sandbox" | "sandboxed") => Self::Restricted,
            _ => Self::Host,
        }
    }
}

/// Whether the restricted profile can be enforced on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    /// The sandbox program was found and this platform implements it.
    pub available: bool,
    /// What is present, or exactly what is missing.
    pub detail: String,
}

/// Check for the sandbox without running a command.
///
/// The answer is a capability, not a promise: the first sandboxed command can
/// still fail, and the tool refuses rather than falling back to the host.
#[must_use]
pub fn restricted_capability() -> Capability {
    #[cfg(target_os = "linux")]
    {
        match bwrap_path() {
            Some(path) => Capability {
                available: true,
                detail: format!("bubblewrap at {}", path.display()),
            },
            None => Capability {
                available: false,
                detail: "bubblewrap (`bwrap`) is not on PATH".to_owned(),
            },
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        Capability {
            available: false,
            detail: "the restricted profile is implemented for Linux only".to_owned(),
        }
    }
}

/// Why a restricted command could not be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxError {
    /// What is missing or could not be arranged, in words a person can act on.
    pub message: String,
}

impl fmt::Display for SandboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for SandboxError {}

/// A command that runs `line` through the platform shell.
///
/// The caller still sets the working directory and the standard handles.
#[must_use]
pub fn shell_command(line: &str) -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;

        let mut command = Command::new("cmd.exe");
        command.arg("/d").arg("/s").arg("/c");
        // `raw_arg` appends the line as cmd should read it; the standard
        // quoting would escape it for a C runtime instead.
        command.raw_arg(line);
        command
    }
    #[cfg(not(windows))]
    {
        let mut command = Command::new("/bin/sh");
        command.arg("-c").arg(line);
        command
    }
}

/// A command for `line` under `profile`.
///
/// `root` is the workspace and `cwd` a directory inside it. A restricted
/// command whose sandbox is unavailable is an error: the caller must report it
/// and refuse, never run the line on the host instead. That refusal is the
/// whole difference between a shown profile and an enforced one.
pub fn shell_command_for(
    profile: Profile,
    line: &str,
    cwd: &Path,
    root: &Path,
) -> Result<Command, SandboxError> {
    match profile {
        Profile::Host => Ok(shell_command(line)),
        Profile::Restricted => sandboxed_shell_command(line, cwd, root),
    }
}

/// Build the bubblewrap command line for `line`.
///
/// The workspace stays writable; the rest of the host filesystem is read-only;
/// `/tmp` and `HOME` are a private tmpfs; `/proc`, `/dev` and a fresh session
/// are provided; the network namespace has no interfaces.
pub fn sandboxed_shell_command(
    line: &str,
    cwd: &Path,
    root: &Path,
) -> Result<Command, SandboxError> {
    let bwrap = bwrap_path().ok_or_else(|| SandboxError {
        message: "the restricted profile needs bubblewrap (`bwrap`) on PATH; \
                  refusing to run the command on the host"
            .to_owned(),
    })?;
    let mut command = Command::new(bwrap);
    command.args(bwrap_args(cwd, root));
    command.arg("/bin/sh").arg("-c").arg(line);
    Ok(command)
}

/// The sandbox arguments shared by every restricted command.
fn bwrap_args(cwd: &Path, root: &Path) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "--die-with-parent",
        "--new-session",
        "--unshare-pid",
        "--unshare-net",
        "--ro-bind",
        "/",
        "/",
        // A private /tmp, then the workspace bound back over it so work inside
        // the root survives; HOME follows the private tmp.
        "--tmpfs",
        "/tmp",
        "--bind",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    args.push(root.as_os_str().to_owned());
    args.push(root.as_os_str().to_owned());
    for flag in [
        "--dev", "/dev", "--proc", "/proc", "--setenv", "HOME", "/tmp",
    ] {
        args.push(OsString::from(flag));
    }
    args.push(OsString::from("--chdir"));
    args.push(cwd.as_os_str().to_owned());
    args
}

/// Locate `bwrap` on `PATH` without running it.
fn bwrap_path() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|directory| directory.join("bwrap"))
        .find(|candidate| candidate.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shell_is_named_and_can_run_a_line() {
        assert!(!SHELL.is_empty());
        let output = shell_command("printf niki")
            .output()
            .expect("the platform shell runs");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout), "niki");
    }

    #[test]
    fn the_profile_value_is_read_or_defaults_to_host() {
        assert_eq!(Profile::from_value(None), Profile::Host);
        assert_eq!(Profile::from_value(Some(" host ")), Profile::Host);
        assert_eq!(Profile::from_value(Some("restricted")), Profile::Restricted);
        assert_eq!(Profile::from_value(Some("sandbox")), Profile::Restricted);
        assert_eq!(Profile::from_value(Some("nonsense")), Profile::Host);
        assert_eq!(Profile::Host.label(), "host");
        assert_eq!(Profile::Restricted.label(), "restricted");
    }

    #[test]
    fn the_sandbox_arguments_keep_the_root_writable_and_cut_the_network() {
        let args = bwrap_args(Path::new("/work/a"), Path::new("/work"));
        let text: Vec<String> = args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for wanted in [
            "--die-with-parent",
            "--new-session",
            "--unshare-net",
            "--ro-bind",
            "--tmpfs",
            "--bind",
            "--chdir",
        ] {
            assert!(text.iter().any(|arg| arg == wanted), "missing {wanted}");
        }
        // `--bind /work /work`: the root is writable inside an otherwise
        // read-only filesystem, and the working directory is the requested one.
        let bind = text.iter().position(|arg| arg == "--bind").expect("bind");
        assert_eq!(text[bind + 1], "/work");
        assert_eq!(text[bind + 2], "/work");
        assert_eq!(text.last().map(String::as_str), Some("/work/a"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_host_profile_still_builds_the_platform_shell() {
        let mut command = shell_command_for(
            Profile::Host,
            "printf niki",
            Path::new("/tmp"),
            Path::new("/tmp"),
        )
        .expect("host command");
        let output = command.output().expect("runs");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "niki");
    }

    /// A real denial matrix. Returns without asserting when bubblewrap is not
    /// installed: the tool refuses in that case, and the phase report records
    /// the missing capability rather than claiming enforcement.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_restricted_profile_denies_outside_writes_and_network_but_allows_the_root() {
        if !restricted_capability().available {
            eprintln!("skipped: {}", restricted_capability().detail);
            return;
        }
        let directory = tempfile::tempdir().expect("tempdir");
        let root = directory.path();
        let inside = root.join("inside.txt");
        let outside = Path::new("/etc/niki-sandbox-test");
        let script = format!(
            "touch ./inside.txt && printf inside-ok; \
             touch {} 2>/dev/null && printf outside-ok || printf outside-denied; \
             printf ' '; \
             python3 -c 'import socket;socket.create_connection((\"1.1.1.1\",53),2)' \
               2>/dev/null && printf net-ok || printf net-denied",
            outside.display()
        );
        let mut command =
            shell_command_for(Profile::Restricted, &script, root, root).expect("sandbox");
        let output = command.output().expect("runs");
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(text.contains("inside-ok"), "{text}");
        assert!(text.contains("outside-denied"), "{text}");
        assert!(text.contains("net-denied"), "{text}");
        assert!(
            inside.exists(),
            "the workspace write is visible to the host"
        );
        assert!(!outside.exists(), "the outside write never landed");
    }
}

/// Put `command` at the head of its own process group on Unix.
///
/// A stop or a timeout then ends the command and everything it started, rather
/// than leaving grandchildren behind. Windows has no equivalent here; a tree
/// stop walks the parent relation with `taskkill /T`.
pub fn own_process_group(command: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    #[cfg(not(unix))]
    {
        let _ = command;
    }
}

/// Kill a process and the children it started.
///
/// On Unix the process is expected to head its own group (see
/// [`own_process_group`]). On Windows the tree is walked by parent id.
pub fn kill_tree(pid: u32) {
    #[cfg(unix)]
    {
        // SAFETY: `kill` takes a signal number and an id; a negative id names a
        // process group. Failure (the group already gone) is ignored.
        unsafe {
            let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

/// Kills the process group of `pid` when dropped, unless disarmed.
///
/// A future that is dropped on a timeout or a cancel never reaches the code
/// that would stop its child, so ownership has to travel with a guard.
#[derive(Debug)]
pub struct KillTree {
    pid: u32,
    armed: bool,
}

impl KillTree {
    /// A guard that will kill `pid`'s group on drop.
    #[must_use]
    pub fn new(pid: u32) -> Self {
        Self { pid, armed: true }
    }

    /// Keep the group alive: the process finished cleanly.
    pub fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for KillTree {
    fn drop(&mut self) {
        if self.armed {
            kill_tree(self.pid);
        }
    }
}
