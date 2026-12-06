use std::fmt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use crate::{Asker, Processes, ToolError, io_error};

/// The workspace a tool may touch, and the channels it may use to reach the
/// person and to track background work.
#[derive(Clone)]
pub struct ToolContext {
    /// Root of the workspace. Paths handed to a tool are joined to it.
    pub root: PathBuf,
    /// The channel `request_user_input` asks through. `None` in a headless run.
    pub asker: Option<Arc<dyn Asker + Send + Sync>>,
    /// The processes `shell` started in the background. `None` in a run with no
    /// screen, where nothing could list or stop them.
    pub processes: Option<Arc<Processes>>,
    /// Which boundary a shell command runs inside. `restricted` is enforced by
    /// [`niki_exec::shell_command_for`]; this crate never falls back to the host.
    pub sandbox: niki_exec::Profile,
    /// The call this context is serving, when an agent is running one.
    ///
    /// The agent fills it on a per-call copy, so a tool that starts work of its
    /// own (a delegated child agent) can say which call and session it serves.
    pub call: Option<CallOrigin>,
}

/// Which tool call, in which session, a [`ToolContext`] serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallOrigin {
    /// The model's id for the call.
    pub id: String,
    /// The session the calling agent reports to hooks, when it has one.
    pub session_id: Option<String>,
}

impl fmt::Debug for ToolContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ToolContext")
            .field("root", &self.root)
            .field("asker", &self.asker.is_some())
            .field("processes", &self.processes.is_some())
            .field("sandbox", &self.sandbox)
            .field("call", &self.call)
            .finish()
    }
}

impl ToolContext {
    /// Canonicalise and validate a workspace root.
    pub fn new(root: impl Into<PathBuf>) -> Result<Self, ToolError> {
        let root = root.into();
        let canonical = root
            .canonicalize()
            .map_err(|source| io_error(&root, source))?;
        Ok(Self {
            root: canonical,
            asker: None,
            processes: None,
            sandbox: niki_exec::Profile::Host,
            call: None,
        })
    }

    /// A copy of this context serving `call`.
    #[must_use]
    pub fn for_call(&self, call: CallOrigin) -> Self {
        let mut copy = self.clone();
        copy.call = Some(call);
        copy
    }

    /// Run shell commands inside `profile` instead of the host.
    ///
    /// A restricted context whose sandbox is unavailable refuses every shell
    /// command; the error names what is missing.
    #[must_use]
    pub fn with_profile(mut self, profile: niki_exec::Profile) -> Self {
        self.sandbox = profile;
        self
    }

    /// Attach the channel `request_user_input` uses to reach the person.
    ///
    /// Without one the tool reports that no interactive user is attached
    /// instead of waiting.
    #[must_use]
    pub fn with_asker(mut self, asker: Arc<dyn Asker + Send + Sync>) -> Self {
        self.asker = Some(asker);
        self
    }

    /// Attach the registry `shell` gives a background command to.
    ///
    /// Without one the shell tool refuses `background` and says to run the
    /// command in the foreground, so a headless run cannot leave work nobody
    /// can list or stop.
    #[must_use]
    pub fn with_processes(mut self, processes: Arc<Processes>) -> Self {
        self.processes = Some(processes);
        self
    }

    /// Resolve a tool path argument against the root, refusing any result that
    /// leaves the workspace.
    ///
    /// The nearest existing ancestor is canonicalised (so symlinks are followed
    /// before the boundary check), remaining components are normalised
    /// lexically, and a final symlink at the leaf is refused when it points
    /// outside the root or is dangling.
    pub fn resolve(&self, raw: &str) -> Result<PathBuf, ToolError> {
        let root = self
            .root
            .canonicalize()
            .map_err(|source| io_error(&self.root, source))?;
        let joined = root.join(raw);

        let mut existing = joined.as_path();
        let ancestor = loop {
            match std::fs::metadata(existing) {
                Ok(_) => break existing,
                Err(source) if source.kind() == std::io::ErrorKind::NotFound => {
                    existing = existing.parent().ok_or_else(|| self.outside(&root, raw))?;
                }
                Err(source) => return Err(io_error(existing, source)),
            }
        };

        let mut resolved = ancestor
            .canonicalize()
            .map_err(|source| io_error(ancestor, source))?;
        // INFALLIBLE: `ancestor` is an ancestor of `joined`, so stripping it succeeds.
        let tail = joined.strip_prefix(ancestor).unwrap_or(&joined);
        for component in tail.components() {
            match component {
                Component::Normal(part) => resolved.push(part),
                Component::CurDir => {}
                Component::ParentDir => {
                    if resolved == root || !resolved.pop() {
                        return Err(self.outside(&root, raw));
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(self.outside(&root, raw));
                }
            }
            if !resolved.starts_with(&root) {
                return Err(self.outside(&root, raw));
            }
        }

        if !resolved.starts_with(&root) {
            return Err(self.outside(&root, raw));
        }

        if let Ok(metadata) = std::fs::symlink_metadata(&resolved)
            && metadata.file_type().is_symlink()
        {
            let target = resolved
                .canonicalize()
                .map_err(|_| self.outside(&root, raw))?;
            if !target.starts_with(&root) {
                return Err(self.outside(&root, raw));
            }
            resolved = target;
        }

        Ok(resolved)
    }

    /// Render a resolved path relative to the root with `/` separators, for
    /// tool output that a model reads on any platform.
    pub fn relative(&self, path: &Path) -> String {
        match path.strip_prefix(&self.root) {
            Ok(rel) if rel.as_os_str().is_empty() => ".".to_owned(),
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => path.to_string_lossy().replace('\\', "/"),
        }
    }

    fn outside(&self, root: &Path, raw: &str) -> ToolError {
        ToolError::OutsideRoot {
            root: root.display().to_string(),
            path: raw.to_owned(),
        }
    }
}
