//! Background shell processes a turn started.
//!
//! A turn usually waits for its shell command to finish. With `background:
//! true` the tool starts the command and returns at once, and the child is kept
//! here so a person can list it and stop it without waiting for the turn. The
//! registry is shared between the turn (which registers) and the screen (which
//! lists and stops), so both sides see the same processes.
//!
//! Status is refreshed when someone looks: [`Processes::list`] and
//! [`Processes::stop`] both reap a child that has already exited, which is
//! enough for a handful of processes and costs no idle task.

use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::process::Child;

/// How a background process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    /// Still running.
    Running,
    /// Exited with this code.
    Exited(i32),
    /// Ended on a signal, or the exit code could not be read.
    Signalled,
}

impl ProcessState {
    /// One word for the list: `running`, `exited`, `failed <code>` or `stopped`.
    #[must_use]
    pub fn label(self) -> String {
        match self {
            Self::Running => "running".to_owned(),
            Self::Exited(0) => "exited".to_owned(),
            Self::Exited(code) => format!("failed {code}"),
            Self::Signalled => "stopped".to_owned(),
        }
    }
}

/// One process, as the screen shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// The number `/stop` takes.
    pub id: u64,
    /// The command line as it was handed to `/bin/sh -c`.
    pub command: String,
    /// The directory the command ran in.
    pub cwd: PathBuf,
    /// The operating system's process id, while it has one.
    pub pid: Option<u32>,
    /// Whether it is still running, and how it ended if not.
    pub state: ProcessState,
    /// How long it has been running, or ran for.
    pub elapsed: Duration,
}

/// What `/stop` did with an id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// A signal was sent; the next list reaps the exit.
    Signalled,
    /// The process had already finished.
    AlreadyFinished,
    /// No process has that id.
    Unknown,
}

#[derive(Debug)]
struct Entry {
    id: u64,
    command: String,
    cwd: PathBuf,
    pid: Option<u32>,
    started: Instant,
    state: ProcessState,
    child: Option<Child>,
}

#[derive(Debug, Default)]
struct Inner {
    next: u64,
    entries: Vec<Entry>,
}

/// The background processes one session started.
///
/// Cloned as an `Arc` into the agent's [`ToolContext`](crate::ToolContext) and
/// the screen, so a process started by a turn can be listed and stopped while
/// the turn runs. Dropping the last clone drops each child, and a child spawned
/// with `kill_on_drop` ends with it.
#[derive(Debug, Default)]
pub struct Processes {
    inner: Mutex<Inner>,
}

impl Processes {
    /// An empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Take ownership of a spawned child and give it the next id.
    pub fn register(&self, command: String, cwd: PathBuf, child: Child) -> u64 {
        let mut inner = self.inner.lock().expect("process registry");
        inner.next += 1;
        let id = inner.next;
        let pid = child.id();
        inner.entries.push(Entry {
            id,
            command,
            cwd,
            pid,
            started: Instant::now(),
            state: ProcessState::Running,
            child: Some(child),
        });
        id
    }

    /// Every process this session started, oldest first, with finished ones
    /// reaped as they are read.
    #[must_use]
    pub fn list(&self) -> Vec<ProcessInfo> {
        let mut inner = self.inner.lock().expect("process registry");
        inner
            .entries
            .iter_mut()
            .map(|entry| {
                refresh(entry);
                ProcessInfo {
                    id: entry.id,
                    command: entry.command.clone(),
                    cwd: entry.cwd.clone(),
                    pid: entry.pid,
                    state: entry.state,
                    elapsed: entry.started.elapsed(),
                }
            })
            .collect()
    }

    /// Ask one process to end.
    pub fn stop(&self, id: u64) -> StopOutcome {
        let mut inner = self.inner.lock().expect("process registry");
        let Some(entry) = inner.entries.iter_mut().find(|entry| entry.id == id) else {
            return StopOutcome::Unknown;
        };
        refresh(entry);
        if entry.state != ProcessState::Running {
            return StopOutcome::AlreadyFinished;
        }
        match entry.child.as_mut() {
            Some(child) => match child.start_kill() {
                Ok(()) => StopOutcome::Signalled,
                Err(_) => StopOutcome::AlreadyFinished,
            },
            None => StopOutcome::AlreadyFinished,
        }
    }

    /// How many processes the session has started, finished ones included.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.lock().expect("process registry").entries.len()
    }

    /// Whether the session has started no processes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Record a child that has exited and release its handle.
fn refresh(entry: &mut Entry) {
    if entry.state != ProcessState::Running {
        return;
    }
    let Some(child) = entry.child.as_mut() else {
        return;
    };
    if let Ok(Some(status)) = child.try_wait() {
        entry.state = match status.code() {
            Some(code) => ProcessState::Exited(code),
            None => ProcessState::Signalled,
        };
        entry.child = None;
    }
}
