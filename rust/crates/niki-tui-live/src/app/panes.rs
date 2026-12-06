//! The workspace rail, the change inspector, and the checks and process panes.

use super::*;

impl App {
    /// Open or close the workspace layout.
    ///
    /// Opening caches the live sessions the rail lists and puts the conversation
    /// cursor on the newest row. Nothing here changes the draft, the scroll
    /// anchor or the transcript; closing restores the classic screen exactly as
    /// it was.
    pub fn toggle_workspace(&mut self) {
        if self.workspace.open {
            self.workspace.close();
            return;
        }
        let rows = self.transcript.rows().len();
        self.workspace.open(rows);
        self.workspace.rail = self.rail_entries();
    }

    /// Whether the workspace layout is showing.
    #[must_use]
    pub fn workspace_open(&self) -> bool {
        self.workspace.open
    }

    /// The workspace layout's state, read-only.
    #[must_use]
    pub fn workspace(&self) -> &WorkspaceState {
        &self.workspace
    }

    /// The band the last draw measured.
    #[must_use]
    pub fn workspace_band(&self) -> Band {
        self.workspace.band
    }

    /// The sessions the rail lists, newest first.
    pub(super) fn rail_entries(&self) -> Vec<RailEntry> {
        let Some(store) = &self.sessions else {
            return Vec::new();
        };
        let Ok(summaries) = store.list_active() else {
            return Vec::new();
        };
        let current = self.session_id();
        summaries
            .iter()
            .take(RESUME_LIMIT)
            .map(|summary| {
                let id = summary.id.as_str().to_owned();
                let live = current == Some(id.as_str());
                let mut state = if live {
                    match self.status.turn {
                        TurnState::Working => RailState::Working,
                        TurnState::Waiting => {
                            self.pending.as_ref().map_or(RailState::Working, |pending| {
                                RailState::Waiting(pending.command.clone())
                            })
                        }
                        TurnState::Failed => RailState::Failed,
                        TurnState::Cancelled => RailState::Cancelled,
                        TurnState::Idle => RailState::Saved,
                    }
                } else {
                    // Another session's live turn is not observable from this
                    // process; the journal is the only evidence.
                    match store.unfinished_calls(&summary.id) {
                        Ok(calls) => match calls.first().and_then(|call| call.call_id.clone()) {
                            Some(call) => RailState::Unfinished(call),
                            None => RailState::Saved,
                        },
                        Err(_) => RailState::Saved,
                    }
                };
                if let Some(key) = state.attention_key()
                    && self.dismissed_attention.contains(&format!("{id}:{key}"))
                {
                    state = RailState::Hidden;
                }
                RailEntry {
                    id,
                    title: summary
                        .title
                        .clone()
                        .or_else(|| summary.first_prompt.clone())
                        .unwrap_or_else(|| "(empty session)".to_owned()),
                    cwd: summary.cwd.clone(),
                    state,
                }
            })
            .collect()
    }

    /// Move focus to the next workspace pane the band can show.
    pub fn focus_next_pane(&mut self) {
        if self.workspace.open {
            self.workspace.cycle_focus();
        }
    }

    /// Save the selection, pin, scroll and scope of the session being left.
    ///
    /// The in-memory copy serves switches inside this process; the store copy
    /// is what a restart reads. A failed write is reported once and never
    /// blocks the switch. The tree digest is left for [`Self::remember_for_exit`]:
    /// a rail switch must not wait on `git status`.
    pub(crate) fn remember_workspace(&mut self) {
        self.save_workspace(None);
    }

    /// Save the view one last time, with the digest a resume compares.
    ///
    /// Only the exit path pays for the two `git` calls; a crash before this
    /// point leaves the tree digest unset, so the resume stays silent rather
    /// than claiming the tree was unchanged.
    pub(crate) fn remember_for_exit(&mut self) {
        let tree = tree_stamp(&self.status.cwd);
        self.save_workspace(tree);
    }

    pub(super) fn save_workspace(&mut self, tree: Option<String>) {
        let Some(id) = self.session_id().map(str::to_owned) else {
            return;
        };
        let snapshot = WorkspaceSnapshot {
            open: self.workspace.open,
            anchor: self.workspace.anchor.clone(),
            selected: self.workspace.selected,
            pinned: self.workspace.pinned,
            inspector: self.workspace.inspector,
            scope: self.workspace.scope,
            expanded: self.workspace.expanded.clone(),
            file: self.workspace.file,
            hunk: self.workspace.hunk,
            change_scroll: self.workspace.scroll,
            transcript_scroll: self.scroll.offset(),
        };
        let view = SavedView {
            snapshot: snapshot.clone(),
            check: self
                .checks
                .last()
                .map(|check| (check.command.clone(), check.exit.word())),
            revision: self.changes.as_ref().map(ChangeSet::revision),
            tree,
        };
        let mut failure = None;
        if let (Some(store), Some(session)) = (&self.sessions, self.session.as_ref())
            && let Err(error) = store.save_view(session, &view.to_json().to_string())
        {
            failure = Some(error.to_string());
        }
        if let Some(error) = failure
            && !self.view_warned
        {
            self.view_warned = true;
            self.transcript.push_notice(format!(
                "warning: the view will not be restored after a restart: {error}"
            ));
        }
        if self.workspace_memory.len() >= WORKSPACE_MEMORY
            && !self.workspace_memory.contains_key(&id)
            && let Some(oldest) = self.workspace_memory.keys().next().cloned()
        {
            self.workspace_memory.remove(&oldest);
        }
        self.workspace_memory.insert(id, snapshot);
    }

    /// Put a returning session's selection and pin back.
    ///
    /// An in-process switch uses the copy made on the way out. A restart has no
    /// such copy, so it reads the view saved beside the session; a session
    /// without one opens exactly as it does today.
    ///
    /// The change view is re-collected rather than reused: the pinned anchor
    /// is matched against fresh bytes, so a hunk that moved reports `moved`
    /// and one that changed reports `stale` instead of pointing elsewhere.
    pub(super) fn restore_workspace(&mut self, id: &str) {
        let snapshot = self.workspace_memory.get(id).cloned().or_else(|| {
            let store = self.sessions.as_ref()?;
            let payload = store.load_view(&SessionId::from_text(id)).ok().flatten()?;
            let value: serde_json::Value = serde_json::from_str(&payload).ok()?;
            SavedView::parse(&value).map(|view| view.snapshot)
        });
        let Some(snapshot) = snapshot else {
            return;
        };
        self.workspace_memory
            .insert(id.to_owned(), snapshot.clone());
        self.workspace.open = snapshot.open;
        self.workspace.anchor = snapshot.anchor;
        self.workspace.selected = snapshot.selected;
        self.workspace.pinned = snapshot.pinned;
        self.workspace.inspector = snapshot.inspector;
        self.workspace.scope = snapshot.scope;
        self.workspace.expanded = snapshot.expanded;
        self.workspace.file = snapshot.file;
        self.workspace.hunk = snapshot.hunk;
        self.workspace.scroll = snapshot.change_scroll;
        self.workspace.clamp(self.transcript.rows().len());
        self.scroll.restore(snapshot.transcript_scroll);
        if self.workspace.inspector == Inspector::Changes {
            self.inspect(snapshot.scope);
        }
    }

    /// Say what the stored session last did and what this restart restored.
    ///
    /// Every line is a stored fact: the last journaled turn, the newest check
    /// that was recorded before the restart, and whether the tree moved while
    /// Niki was closed. Nothing here claims a check is still fresh; the check
    /// line says to re-run it, and the ordinary `stale` badge takes over once
    /// the checks pane has a new result.
    pub(super) fn resume_notice(&mut self, id: &str) {
        let session = SessionId::from_text(id);
        let Some(store) = self.sessions.as_ref() else {
            return;
        };
        let events = store.events(&session).unwrap_or_default();
        let view = store
            .load_view(&session)
            .ok()
            .flatten()
            .and_then(|payload| serde_json::from_str::<serde_json::Value>(&payload).ok())
            .and_then(|value| SavedView::parse(&value));
        let last_turn = events.iter().map(|event| event.turn).max();
        let stop = events
            .iter()
            .rev()
            .find(|event| event.kind == "turn_end")
            .and_then(|event| serde_json::from_str::<serde_json::Value>(&event.payload).ok())
            .and_then(|payload| payload.get("reason")?.as_str().map(str::to_owned));
        let stamp = tree_stamp(&self.status.cwd);
        let current_revision = self.changes.as_ref().map(ChangeSet::revision);
        let mut notices = Vec::new();
        if let Some(turn) = last_turn {
            let stopped = match stop.as_deref() {
                Some("end_turn") => " · finished".to_owned(),
                Some("cancelled") => " · cancelled".to_owned(),
                Some("error") => " · failed".to_owned(),
                Some(other) => format!(" · {other}"),
                None => String::new(),
            };
            notices.push(format!("left after turn {turn}{stopped}"));
        }
        if let Some(view) = &view {
            if let Some((command, word)) = &view.check {
                let stale = view
                    .revision
                    .as_ref()
                    .zip(current_revision.as_ref())
                    .is_some_and(|(saved, now)| saved != now);
                let state = if stale {
                    "stale: the tree changed since that check"
                } else {
                    "recorded before this restart; re-run to confirm"
                };
                notices.push(format!("last check: {command} · {word} · {state}"));
            }
            if let (Some(saved), Some(now)) = (view.tree.as_ref(), stamp.as_ref()) {
                notices.push(if saved == now {
                    "the tree is unchanged since you left".to_owned()
                } else {
                    "the tree changed since you left".to_owned()
                });
            }
        }
        if let Some(anchor) = &self.workspace.anchor {
            notices.push(format!(
                "pinned {} is open from last time",
                anchor.range_label()
            ));
        }
        for notice in notices {
            self.transcript.push_notice(notice);
        }
    }

    /// Enter on the rail: open the selected session, or say why it cannot.
    pub(super) fn activate_rail(&mut self) -> Option<Command> {
        let entry = self
            .workspace
            .rail
            .get(self.workspace.rail_selected)
            .cloned()?;
        if self.session_id() == Some(entry.id.as_str()) {
            self.transcript
                .push_notice("this is the session you are in");
            return None;
        }
        if !same_root(&entry.cwd, &self.status.cwd) {
            self.transcript.push_notice(format!(
                "{} is rooted at {}; run `niki --root {}` to open it",
                entry.title, entry.cwd, entry.cwd
            ));
            return None;
        }
        self.resume(Some(&entry.id))
    }

    /// Ctrl+X on the rail: fold the attention marker without answering it.
    pub(super) fn dismiss_attention(&mut self) {
        let Some(entry) = self
            .workspace
            .rail
            .get(self.workspace.rail_selected)
            .cloned()
        else {
            return;
        };
        let Some(key) = entry.state.attention_key() else {
            self.transcript
                .push_notice("this session has no attention marker");
            return;
        };
        let marker = format!("{}:{}", entry.id, key);
        if !self.dismissed_attention.insert(marker) {
            return;
        }
        if let Some(row) = self
            .workspace
            .rail
            .iter_mut()
            .find(|row| row.id == entry.id)
        {
            row.state = RailState::Hidden;
        }
        self.transcript.push_notice(format!(
            "hid the attention marker for {}; the request is still pending",
            entry.title
        ));
    }

    /// Move the conversation or rail cursor, keeping the composer untouched.
    pub fn workspace_move(&mut self, delta: isize) {
        if !self.workspace.open {
            return;
        }
        match self.workspace.focus {
            Pane::Rail => {
                self.workspace.move_rail(delta);
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Changes => {
                if let Some(changes) = self.changes.as_ref() {
                    if changes.scope == Scope::AllFiles {
                        self.workspace.move_all(delta, changes);
                    } else {
                        self.workspace.move_change(delta, changes);
                    }
                }
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Checks => {
                self.workspace.move_check(delta, self.checks.len());
            }
            Pane::Inspector if self.workspace.inspector == Inspector::Processes => {
                let listed = self.process_list().len();
                self.workspace.move_process(delta, listed);
            }
            Pane::Inspector if self.workspace.inspector == Inspector::File => {
                self.scroll_file(delta);
            }
            Pane::Conversation | Pane::Inspector => {
                let rows = self.transcript.rows().len();
                self.workspace.move_selection(delta, rows);
            }
        }
    }

    /// Show the change view, opening the workspace and collecting its scope.
    ///
    /// The collection runs on its own thread, so this answers while a turn is
    /// running; the inspector repaints when the answer arrives.
    pub fn inspect_changes(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_changes(self.workspace.scope);
        self.inspect(self.workspace.scope);
    }

    /// Switch the change view to the next scope.
    pub fn cycle_scope(&mut self) {
        if !self.workspace.open || self.workspace.inspector != Inspector::Changes {
            return;
        }
        self.workspace.scope = self.workspace.scope.next();
        self.workspace.show_changes(self.workspace.scope);
        self.inspect(self.workspace.scope);
    }

    /// Open the inspector on the selected row, or refresh the change view.
    ///
    /// In the all-files scope the refresh is also the expansion request: the
    /// selected path is the one whose hunks the next collection reads.
    pub fn inspect_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            if self.workspace.scope == Scope::AllFiles
                && let Some(changes) = self.changes.as_ref()
                && let Some(entry) = changes.entries.get(self.workspace.file)
            {
                self.workspace.expanded = Some(entry.path.clone());
            }
            self.inspect(self.workspace.scope);
            return;
        }
        if self.workspace.inspector == Inspector::Checks {
            self.transcript
                .push_notice("checks need no inspect step; f9 attaches the selected one");
            return;
        }
        if self.workspace.inspector == Inspector::Processes {
            self.transcript
                .push_notice("ctrl+x stops the selected process; f9 does not attach it");
            return;
        }
        if self.workspace.inspector == Inspector::File {
            self.transcript
                .push_notice("the file is already open; f9 puts its path and line in the draft");
            return;
        }
        if self.workspace.selected.is_none() {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        }
        self.workspace.inspector_open = true;
        self.workspace.focus = Pane::Inspector;
    }

    /// Pin the selected row or hunk so new output cannot pull it away.
    pub fn pin_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if matches!(
            self.workspace.inspector,
            Inspector::Checks | Inspector::Processes
        ) {
            self.transcript
                .push_notice("checks and processes are already pinned evidence");
            return;
        }
        if self.workspace.inspector == Inspector::File {
            self.transcript
                .push_notice("a file view stays where it is; new output does not move it");
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            if self.all_files_unexpanded() {
                self.transcript
                    .push_notice("f7 expands the selected file first");
                return;
            }
            let Some(changes) = self.changes.as_ref() else {
                self.transcript
                    .push_notice("no change view yet; f4 collects one");
                return;
            };
            match self.workspace.pin_hunk(changes) {
                Some(anchor) => self
                    .transcript
                    .push_notice(format!("pinned {}", anchor.range_label())),
                None => self
                    .transcript
                    .push_notice("select a hunk with up or down first"),
            }
            return;
        }
        let Some(index) = self.workspace.selected else {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        };
        self.workspace.pinned = Some(index);
        self.workspace.inspector_open = true;
        self.workspace.focus = Pane::Inspector;
    }

    /// Put the inspected row's or hunk's reference in the draft, at the caret.
    ///
    /// A reference is visible and editable, so a correction typed after it
    /// reaches the model with the evidence it names. A pinned hunk wins over
    /// the cursor: the comment stays on the lines the person pinned, and a
    /// stale pin is refused rather than moved to a different hunk.
    pub fn attach_selected(&mut self) {
        if !self.workspace.open {
            return;
        }
        if self.workspace.inspector == Inspector::Changes {
            self.attach_change();
            return;
        }
        if self.workspace.inspector == Inspector::Checks {
            self.attach_check();
            return;
        }
        if self.workspace.inspector == Inspector::Processes {
            self.transcript
                .push_notice("the processes pane has no attachment; ctrl+x stops the selection");
            return;
        }
        if self.workspace.inspector == Inspector::File {
            let Some(view) = self.workspace.file_view.as_ref() else {
                return;
            };
            let reference = match view.line {
                Some(line) => format!("{}:{line} ", view.path),
                None => format!("{} ", view.path),
            };
            self.attach_text(reference);
            return;
        }
        let Some(index) = self.workspace.inspected() else {
            self.transcript
                .push_notice("select a transcript row with up or down first");
            return;
        };
        let Some(row) = self.transcript.rows().get(index) else {
            return;
        };
        let reference = attachment_reference(index, row);
        self.attach_text(reference);
    }

    /// Insert one attached reference and remember it for the receipt.
    pub(super) fn attach_text(&mut self, text: String) {
        let label = text.lines().next().unwrap_or_default().to_owned();
        let lines = text.lines().count();
        let chars = text.chars().count();
        self.composer.insert_str(&text);
        self.history.reset();
        self.refresh_completion();
        self.evidence.push(Evidence {
            text,
            label,
            lines,
            chars,
            revision: self.edit_serial,
        });
    }

    /// Attach the pinned hunk, or the selected one when nothing is pinned.
    pub(super) fn attach_change(&mut self) {
        if self.all_files_unexpanded() {
            self.transcript
                .push_notice("f7 expands the selected file first");
            return;
        }
        let Some(changes) = self.changes.as_ref() else {
            self.transcript
                .push_notice("no change view yet; f4 collects one");
            return;
        };
        let reference = match self.workspace.anchor_state(changes) {
            AnchorState::Fresh(anchor) => {
                let Some((entry, change)) = changes.hunk_at(&anchor) else {
                    self.transcript.push_notice(format!(
                        "the pinned hunk at {} is gone; f8 re-pins the selection",
                        anchor.range_label()
                    ));
                    return;
                };
                change::attachment_text(entry, change)
            }
            AnchorState::Moved(current) => {
                let pinned = self.workspace.anchor.as_ref().expect("moved has an anchor");
                let Some((entry, change)) = changes.hunk_at(&current) else {
                    self.transcript.push_notice(format!(
                        "the pinned hunk at {} is gone; f8 re-pins the selection",
                        pinned.range_label()
                    ));
                    return;
                };
                // The comment keeps its own words but names both ranges, so a
                // moved hunk is offered rather than silently retargeted.
                format!(
                    "[moved from {} to {}]\n{}",
                    pinned.range_label(),
                    current.range_label(),
                    change::attachment_text(entry, change)
                )
            }
            AnchorState::Stale => {
                let anchor = self.workspace.anchor.as_ref().expect("stale has an anchor");
                self.transcript.push_notice(format!(
                    "the pinned hunk at {} changed; f8 re-pins the selection",
                    anchor.range_label()
                ));
                return;
            }
            AnchorState::Gone => {
                let anchor = self.workspace.anchor.as_ref().expect("gone has an anchor");
                self.transcript.push_notice(format!(
                    "{} is no longer in this view; f3 switches to the working tree",
                    anchor.path
                ));
                return;
            }
            AnchorState::None => {
                let Some((entry, change)) = self.workspace.selected_change(changes) else {
                    self.transcript
                        .push_notice("select a hunk with up or down first");
                    return;
                };
                change::attachment_text(entry, change)
            }
        };
        self.attach_text(reference);
    }

    /// Open the receipt for the draft as it stands.
    ///
    /// Only items whose exact text is still in the draft are listed, so an
    /// edited or deleted reference simply stops appearing. The facts name the
    /// limits too: token counts are a rough local estimate and provider-managed
    /// context is not visible here.
    pub fn open_receipt(&mut self) {
        let text = self.composer.text().to_owned();
        let mut items = Vec::new();
        let mut references = 0;
        for evidence in &self.evidence {
            if !text.contains(&evidence.text) {
                continue;
            }
            references += 1;
            items.push(ReceiptItem {
                label: evidence.label.clone(),
                detail: format!(
                    "{} · {} · edit {}",
                    plural(evidence.lines, "line"),
                    plural(evidence.chars, "char"),
                    evidence.revision
                ),
                preview: evidence.text.lines().take(40).map(str::to_owned).collect(),
                target: ReceiptTarget::Text(evidence.text.clone()),
            });
        }
        let mut images = 0;
        for attached in &self.images {
            let chip = image_chip(attached.number, &attached.image.name);
            if !text.contains(&chip) {
                continue;
            }
            images += 1;
            let image = &attached.image;
            items.push(ReceiptItem {
                label: chip.clone(),
                detail: format!(
                    "{}×{} {} · {}",
                    image.width,
                    image.height,
                    image.media_type.extension(),
                    human_bytes(image.byte_size())
                ),
                preview: Vec::new(),
                target: ReceiptTarget::Image(chip),
            });
        }
        let chars = text.chars().count();
        let lines = text.lines().count();
        let mut facts = vec![
            format!(
                "next request: {} · {} · about {} tokens (rough local estimate)",
                plural(lines, "line"),
                plural(chars, "char"),
                chars / 4
            ),
            format!(
                "attached: {} · {} (image bytes are sent beside the text)",
                plural(references, "reference"),
                plural(images, "image")
            ),
        ];
        let pinned = match self.workspace.anchor.as_ref() {
            Some(anchor) => {
                let state = self.changes.as_ref().map_or("not collected", |changes| {
                    self.workspace.anchor_state(changes).word()
                });
                format!("pinned: {} · {state}", anchor.range_label())
            }
            None => "pinned: nothing".to_owned(),
        };
        facts.push(pinned);
        facts.push(format!("model: {}", self.status.model));
        facts.push(
            "not shown: provider-managed context, tool schemas and the system prompt".to_owned(),
        );
        self.modal = Some(Modal::Receipt(ReceiptModal::new(items, facts)));
    }

    /// Whether the all-files list is showing with nothing expanded, so there is
    /// no hunk to pin or attach yet.
    pub(super) fn all_files_unexpanded(&self) -> bool {
        self.changes.as_ref().is_some_and(|changes| {
            changes.scope == Scope::AllFiles
                && changes
                    .entries
                    .get(self.workspace.file)
                    .is_none_or(|entry| entry.hunks.is_empty())
        })
    }

    /// Scroll the change view by `delta` lines.
    pub(super) fn scroll_inspector(&mut self, delta: isize) {
        let total = self
            .changes
            .as_ref()
            .map_or(0, |changes| change::view_lines(changes).len());
        self.workspace.scroll_changes(delta, total);
    }

    /// Let the inspector own the body, or give it back.
    pub fn maximize_inspector(&mut self) {
        if !self.workspace.open {
            return;
        }
        self.workspace.maximized = !self.workspace.maximized;
        if self.workspace.maximized {
            self.workspace.inspector_open = true;
            self.workspace.focus = Pane::Inspector;
        }
    }

    /// Show the checks pane, opening the workspace when it is closed.
    pub fn open_checks(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_checks();
        self.workspace.move_check(0, self.checks.len());
    }

    /// Read `raw` and show it in the file inspector, opening the workspace
    /// when it is closed. `line` is 1-based.
    ///
    /// The file is read here, once; a path outside the workspace, a missing or
    /// binary file, or a directory opens the pane with the reason instead.
    pub fn open_file(&mut self, raw: &str, line: Option<usize>) {
        let view = crate::file_view::load(Path::new(&self.status.cwd), raw, line);
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.maximized = false;
        self.workspace.show_file(view);
    }

    /// Scroll the file inspector by `delta` lines.
    pub(super) fn scroll_file(&mut self, delta: isize) {
        if let Some(view) = self.workspace.file_view.as_mut() {
            view.scroll_by(delta);
        }
    }

    /// Open the file a transcript click landed on.
    ///
    /// `column` and `row` are terminal cells. Only a click on the transcript
    /// as it was last drawn counts, and only on a token that names a file in
    /// the workspace; anything else does nothing and returns `false`.
    pub fn click(&mut self, column: u16, row: u16) -> bool {
        if self.modal.is_some() || self.transcript_overlay.is_some() {
            return false;
        }
        let Some(area) = self.hit.transcript else {
            return false;
        };
        if !contains(area, column, row) {
            return false;
        }
        let Some(text) = self.hit.lines.get(usize::from(row - area.y)) else {
            return false;
        };
        let Some((raw, line)) = crate::file_view::reference_at(text, usize::from(column - area.x))
        else {
            return false;
        };
        if crate::file_view::resolve(Path::new(&self.status.cwd), &raw).is_none() {
            return false;
        }
        self.open_file(&raw, line);
        true
    }

    /// Show the background-processes pane, opening the workspace when closed.
    pub fn open_processes(&mut self) {
        if !self.workspace.open {
            let rows = self.transcript.rows().len();
            self.workspace.open(rows);
            self.workspace.rail = self.rail_entries();
        }
        self.workspace.show_processes();
        self.workspace.move_process(0, self.process_list().len());
    }

    /// The shell checks this session recorded, oldest first.
    #[must_use]
    pub fn checks(&self) -> &[CheckRecord] {
        &self.checks
    }

    /// The current edit serial; a check with a lower serial is stale.
    #[must_use]
    pub fn edit_serial(&self) -> u64 {
        self.edit_serial
    }

    /// The background processes the host shared, refreshed from the registry.
    #[must_use]
    pub fn process_list(&self) -> Vec<ProcessInfo> {
        self.processes
            .as_ref()
            .map(|processes| processes.list())
            .unwrap_or_default()
    }

    /// Stop the process selected in the processes pane, and no other.
    pub fn stop_selected_process(&mut self) {
        if !self.workspace.open || self.workspace.inspector != Inspector::Processes {
            self.transcript
                .push_notice("open the processes pane with f12 first");
            return;
        }
        let listed = self.process_list();
        let Some(info) = listed.get(self.workspace.process_selected) else {
            self.transcript
                .push_notice("no background process is selected");
            return;
        };
        let Some(processes) = self.processes.clone() else {
            self.transcript.push_notice("no background processes");
            return;
        };
        match processes.stop(info.id) {
            StopOutcome::Signalled => self
                .transcript
                .push_notice(format!("stop requested for process {}", info.id)),
            StopOutcome::AlreadyFinished => self
                .transcript
                .push_notice(format!("process {} had already finished", info.id)),
            StopOutcome::Unknown => self
                .transcript
                .push_notice(format!("no background process {}", info.id)),
        }
    }

    /// Put the selected check's command and bounded output in the draft.
    pub(super) fn attach_check(&mut self) {
        let Some(check) = self.checks.get(self.workspace.check_selected) else {
            self.transcript
                .push_notice("no check is selected; f11 lists them");
            return;
        };
        let reference = check.attachment_text(self.edit_serial);
        self.attach_text(reference);
    }

    /// Scroll the checks detail by `delta` lines.
    pub(super) fn scroll_checks(&mut self, delta: isize) {
        let total = self
            .checks
            .get(self.workspace.check_selected)
            .map_or(0, checks::detail_height);
        self.workspace.scroll_check(delta, total);
    }

    /// Scroll the process detail by `delta` lines.
    pub(super) fn scroll_processes(&mut self, delta: isize) {
        let total = self
            .process_list()
            .get(self.workspace.process_selected)
            .map_or(0, |info| checks::process_detail(info).len());
        self.workspace.scroll_process(delta, total);
    }
}
