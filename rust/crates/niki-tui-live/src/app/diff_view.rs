//! `/diff` and the change inspector: collecting the working-tree diff on its
//! own thread and adding it to the view when it arrives.

use super::*;

impl App {
    /// `/diff`: the working tree's staged, unstaged and untracked changes.
    ///
    /// Collection runs on its own thread, so the command answers while a turn
    /// is running and a slow repository never blocks the composer. The rows
    /// are appended when the collection arrives: the event loop calls
    /// [`App::poll_diff`] each frame, and a host with no frame loop waits with
    /// [`App::wait_for_diff`].
    pub(super) fn show_diff(&mut self, argument: Option<&str>) {
        let sections = match argument {
            Some(argument) => match DiffSection::from_argument(argument) {
                Some(section) => vec![section],
                None => {
                    self.transcript.push_notice(format!(
                        "there is no {argument} section; try staged, unstaged, untracked"
                    ));
                    return;
                }
            },
            None => DiffSection::ALL.to_vec(),
        };
        self.collect(change::Request::WorkingTree {
            root: PathBuf::from(&self.status.cwd),
            sections,
            theme: diff_theme(self.palette),
            edits: self.turn_edits.clone(),
        });
    }

    /// Collect the change view one scope shows.
    ///
    /// The workspace inspector calls this for its scope switch and for its
    /// refresh; a classic screen still reports what arrived as a one-line
    /// notice.
    pub fn inspect(&mut self, scope: Scope) {
        let root = PathBuf::from(&self.status.cwd);
        let edits = self.turn_edits.clone();
        let request = match scope {
            Scope::ThisTurn => change::Request::ThisTurn { root, edits },
            Scope::WorkingTree => change::Request::WorkingTree {
                root,
                sections: DiffSection::ALL.to_vec(),
                theme: diff_theme(self.palette),
                edits,
            },
            Scope::AllFiles => change::Request::AllFiles {
                root,
                expand: self.workspace.expanded.clone(),
                theme: diff_theme(self.palette),
                edits,
            },
        };
        self.collect(request);
    }

    /// Start one collection, replacing the one already in flight.
    pub(super) fn collect(&mut self, request: change::Request) {
        self.diff_generation += 1;
        self.diff_job = Some(change::spawn(self.diff_generation, request));
    }

    /// Whether a collection is in flight.
    #[must_use]
    pub fn diff_pending(&self) -> bool {
        self.diff_job.is_some()
    }

    /// Apply a finished collection without blocking. Returns whether one was
    /// applied, so the event loop knows to redraw.
    pub fn poll_diff(&mut self) -> bool {
        let generation = self.diff_generation;
        let Some(outcome) = self.diff_job.as_ref().and_then(change::Job::try_recv) else {
            return false;
        };
        self.diff_job = None;
        if outcome.generation != generation {
            return false;
        }
        self.apply_collection(outcome)
    }

    /// Wait at most `timeout` for the collection in flight.
    ///
    /// A host with no frame loop uses this; the terminal loop polls instead, so
    /// a key press never waits for git.
    pub fn wait_for_diff(&mut self, timeout: Duration) -> bool {
        let Some(job) = self.diff_job.take() else {
            return false;
        };
        match job.recv_timeout(timeout) {
            Some(outcome) => {
                if outcome.generation != self.diff_generation {
                    return false;
                }
                self.apply_collection(outcome)
            }
            None => {
                self.diff_job = Some(job);
                false
            }
        }
    }

    /// The last collected change view, when there is one.
    #[must_use]
    pub fn changes(&self) -> Option<&ChangeSet> {
        self.changes.as_ref()
    }

    pub(super) fn apply_collection(&mut self, outcome: change::Outcome) -> bool {
        let summary = describe_changes(&outcome.changes);
        self.changes = Some(outcome.changes);
        if let Some(changes) = self.changes.as_ref() {
            self.workspace.refresh_changes(changes);
        }
        match outcome.views {
            Some(views) => self.push_diff_rows(views),
            None => match outcome.error {
                Some(error) => self.transcript.push_notice(error),
                None => self.transcript.push_notice(summary),
            },
        }
        true
    }

    /// Append the rows `/diff` paints: one per file under its section heading,
    /// then what the cap kept back and the section summary.
    pub(super) fn push_diff_rows(&mut self, views: Vec<diff_source::SectionView>) {
        if views.iter().all(|view| view.files.is_empty()) {
            self.transcript.push_notice("no changes");
            return;
        }
        for view in views {
            if view.files.is_empty() {
                continue;
            }
            self.transcript.push_notice(view.section.name());
            for file in view.files {
                match file.note {
                    Some(note) => self
                        .transcript
                        .push_notice(format!("{}: {note}", file.path)),
                    None => self.transcript.push_diff(&file.path, file.rendered),
                }
            }
            if let Some(withheld) =
                diff_source::withheld_line(view.withheld_files, view.withheld_lines)
            {
                self.transcript.push_notice(withheld);
            }
            self.transcript.push_notice(diff_source::summary_line(
                view.file_count,
                view.additions,
                view.deletions,
            ));
        }
    }
}
