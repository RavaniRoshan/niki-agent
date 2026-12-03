//! Resuming, forking, archiving and listing sessions, and writing turns to the store.

use super::*;

impl App {
    /// `/resume`: list live saved sessions, or rebuild one into the view.
    ///
    /// The list leaves archived sessions out, but a full id still opens one,
    /// because the person named it rather than picking it from the list.
    pub(super) fn resume(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/resume") {
            return None;
        }
        self.remember_workspace();
        self.stash_draft();
        let Some(store) = &self.sessions else {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        };
        let summaries = match store.list_active() {
            Ok(summaries) => summaries,
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not list the sessions: {error}"));
                return None;
            }
        };
        let Some(target) = target else {
            self.list_sessions(&summaries);
            return None;
        };
        let chosen = if let Ok(index) = target.parse::<usize>() {
            index
                .checked_sub(1)
                .and_then(|index| summaries.get(index))
                .map(|summary| summary.id.clone())
        } else if let Some(summary) = summaries
            .iter()
            .find(|summary| summary.id.as_str().starts_with(target))
        {
            Some(summary.id.clone())
        } else {
            match store.find(target) {
                Ok(summary) => summary.map(|summary| summary.id),
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            }
        };
        let Some(id) = chosen else {
            self.transcript.push_notice(format!(
                "there is no saved session {target}; /resume lists them"
            ));
            return None;
        };
        match store.load(&id) {
            Ok(messages) => {
                let returning = id.as_str().to_owned();
                let (history, report) = niki_agent::history::restore(store, &id, &messages);
                self.transcript.clear();
                for message in &messages {
                    self.replay(&message.role, &message.content, &message.images);
                }
                let count = messages.len();
                self.transcript.push_notice(format!(
                    "resumed {} ({})",
                    id.as_str(),
                    plural(count, "message")
                ));
                if report.missing_images > 0 {
                    self.transcript.push_notice(format!(
                        "{} attached image(s) are no longer on disk; the model will not see them",
                        report.missing_images
                    ));
                }
                self.session = Some(id);
                self.turn_edits.clear();
                self.undoable.clear();
                self.model_note = None;
                self.checks.clear();
                self.next_check_id = 0;
                self.edit_serial = 0;
                self.pending_check = None;
                self.workspace.check_selected = 0;
                self.workspace.checks_scroll = 0;
                self.workspace.process_selected = 0;
                self.workspace.processes_scroll = 0;
                self.changes = None;
                self.workspace.expanded = None;
                self.workspace.anchor = None;
                self.workspace.inspector = Inspector::Row;
                self.saved_turn = count > 0;
                self.turn_start = None;
                self.scroll.reset();
                self.status.turn = TurnState::Idle;
                self.restore_draft();
                self.warn_unfinished();
                self.restore_workspace(&returning);
                self.resume_notice(&returning);
                Some(Command::LoadHistory(history))
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not resume {target}: {error}"));
                None
            }
        }
    }

    /// `/fork [id]`: copy a saved session — this one by default — and open the
    /// copy, so an experiment never writes over the conversation it came from.
    pub(super) fn fork_session(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/fork") {
            return None;
        }
        if self.sessions.is_none() {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        }
        let source = match target {
            Some(target) => match self.named_session(target) {
                Ok(Some(id)) => id,
                Ok(None) => {
                    self.transcript.push_notice(format!(
                        "there is no saved session {target}; /resume lists them"
                    ));
                    return None;
                }
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            },
            None => match &self.session {
                Some(id) => id.clone(),
                None => {
                    self.transcript.push_notice(
                        "this session has not been saved yet; /fork <id> copies a saved one",
                    );
                    return None;
                }
            },
        };
        let forked = self
            .sessions
            .as_ref()
            .expect("the store exists")
            .fork(&source);
        match forked {
            Ok(forked) => {
                let command = self.resume(Some(forked.as_str()));
                self.transcript.push_notice(format!(
                    "forked {} from {}",
                    forked.as_str(),
                    source.as_str()
                ));
                command
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not fork {}: {error}", source.as_str()));
                None
            }
        }
    }

    /// `/archive [id]`: hide a saved session from the lists — this one by
    /// default — and, when it was this one, start fresh.
    ///
    /// The archived session stays reachable by id, which is what `niki
    /// sessions archive` does; nothing is deleted.
    pub(super) fn archive_session(&mut self, target: Option<&str>) -> Option<Command> {
        if self.refuse_while_busy("/archive") {
            return None;
        }
        if self.sessions.is_none() {
            self.transcript
                .push_notice("no sessions are saved in this build");
            return None;
        }
        let (id, current) = match target {
            Some(target) => match self.named_session(target) {
                Ok(Some(id)) => {
                    let current = self.session.as_ref() == Some(&id);
                    (id, current)
                }
                Ok(None) => {
                    self.transcript.push_notice(format!(
                        "there is no saved session {target}; /resume lists them"
                    ));
                    return None;
                }
                Err(error) => {
                    self.transcript
                        .push_notice(format!("could not look up the session: {error}"));
                    return None;
                }
            },
            None => match &self.session {
                Some(id) => (id.clone(), true),
                None => {
                    self.transcript.push_notice(
                        "this session has not been saved yet; /archive <id> hides a saved one",
                    );
                    return None;
                }
            },
        };
        let archived = self
            .sessions
            .as_ref()
            .expect("the store exists")
            .set_archived(&id, true);
        match archived {
            Ok(()) if current => {
                self.transcript.clear();
                self.pastes.clear();
                self.images.clear();
                self.attach_serial = 0;
                self.scroll.reset();
                self.turn_start = None;
                self.queued.clear();
                self.new_session();
                let next = self
                    .session
                    .as_ref()
                    .map_or_else(|| "a fresh session".to_owned(), |id| id.as_str().to_owned());
                self.transcript.push_notice(format!(
                    "archived {} · started {next}; niki sessions archive --undo restores it",
                    id.as_str()
                ));
                Some(Command::ClearApprovals)
            }
            Ok(()) => {
                self.transcript
                    .push_notice(format!("archived {}", id.as_str()));
                if self.workspace.open {
                    self.workspace.rail = self.rail_entries();
                    self.workspace.rail_selected = self
                        .workspace
                        .rail_selected
                        .min(self.workspace.rail.len().saturating_sub(1));
                }
                None
            }
            Err(error) => {
                self.transcript
                    .push_notice(format!("could not archive {}: {error}", id.as_str()));
                None
            }
        }
    }

    /// The saved session `target` names: its id, a unique id prefix, or a
    /// one-based index into the active list `/resume` prints.
    pub(super) fn named_session(&self, target: &str) -> Result<Option<SessionId>, String> {
        let Some(store) = &self.sessions else {
            return Ok(None);
        };
        if let Ok(index) = target.parse::<usize>() {
            let summaries = store.list_active().map_err(|error| error.to_string())?;
            return Ok(index
                .checked_sub(1)
                .and_then(|index| summaries.get(index))
                .map(|summary| summary.id.clone()));
        }
        if let Some(summary) = store
            .list_active()
            .map_err(|error| error.to_string())?
            .into_iter()
            .find(|summary| summary.id.as_str().starts_with(target))
        {
            return Ok(Some(summary.id));
        }
        Ok(store
            .find(target)
            .map_err(|error| error.to_string())?
            .map(|summary| summary.id))
    }

    pub(super) fn list_sessions(&mut self, summaries: &[Summary]) {
        if summaries.is_empty() {
            self.transcript.push_notice("no sessions are saved yet");
            return;
        }
        self.transcript
            .push_notice("recent sessions; /resume <index> or /resume <id> opens one".to_owned());
        for (index, summary) in summaries.iter().take(RESUME_LIMIT).enumerate() {
            self.transcript.push_notice(format!(
                "{}. {} ({}); {}",
                index + 1,
                summary.id,
                plural(
                    usize::try_from(summary.messages).unwrap_or(usize::MAX),
                    "message"
                ),
                summary.cwd
            ));
        }
        if summaries.len() > RESUME_LIMIT {
            self.transcript.push_notice(format!(
                "and {} more",
                plural(summaries.len() - RESUME_LIMIT, "session")
            ));
        }
    }

    /// Create the session row a fresh view writes into.
    ///
    /// A new session also forgets the approvals granted "for this session": the
    /// rules live only in memory and must not outlive the session they were
    /// given in. The configured shell allow-list is untouched.
    pub(super) fn new_session(&mut self) {
        self.remember_workspace();
        self.stash_draft();
        self.session = None;
        self.turn_edits.clear();
        self.undoable.clear();
        self.model_note = None;
        self.checks.clear();
        self.next_check_id = 0;
        self.edit_serial = 0;
        self.pending_check = None;
        self.workspace.check_selected = 0;
        self.workspace.checks_scroll = 0;
        self.workspace.process_selected = 0;
        self.workspace.processes_scroll = 0;
        self.changes = None;
        self.workspace.expanded = None;
        self.workspace.anchor = None;
        self.workspace.inspector = Inspector::Row;
        self.saved_turn = false;
        self.session_allow = ProgramAllow::default();
        self.preview_capture = None;
        self.preview_screenshot = None;
        self.previous_screenshot = None;
        self.shot_serial = 0;
        let created = self
            .sessions
            .as_ref()
            .map(|store| store.create(&self.status.cwd));
        match created {
            Some(Ok(id)) => self.session = Some(id),
            Some(Err(error)) => self
                .transcript
                .push_notice(format!("warning: this session will not be saved: {error}")),
            None => {}
        }
        self.restore_draft();
        if self.workspace.open {
            self.workspace.rail = self.rail_entries();
            self.workspace.rail_selected = 0;
        }
    }

    /// Append the rows of the turn that just finished to the session store.
    ///
    /// Only the rows of this turn are written, and a failed or cancelled turn
    /// is kept as far as it got (RULES.md 6).
    pub(super) fn persist_turn(&mut self) {
        let Some(start) = self.turn_start.take() else {
            return;
        };
        let (Some(store), Some(session)) = (&self.sessions, &self.session) else {
            return;
        };
        let mut failure = None;
        let mut saved = false;
        let images = std::mem::take(&mut self.turn_images);
        let mut attached = false;
        {
            let rows = self.transcript.rows();
            for row in rows.iter().skip(start) {
                let Some((role, content)) = persisted(row) else {
                    continue;
                };
                // The prompt row carries the images; every other row of the
                // turn is text.
                let payload: &[Image] = if role == "user" && !attached {
                    attached = true;
                    &images
                } else {
                    &[]
                };
                match store.append_with_images(session, role, &content, payload) {
                    Ok(_) => saved = true,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                }
            }
        }
        if saved {
            self.saved_turn = true;
        }
        if let Some(error) = failure {
            self.transcript
                .push_notice(format!("warning: the session was not saved: {error}"));
        }
    }

    /// Rebuild one stored message into the view.
    ///
    /// A prompt whose images were stored says so when their files have since
    /// gone: the chip stays in the text, but the bytes cannot be shown again and
    /// the row should not pretend otherwise.
    pub(super) fn replay(&mut self, role: &str, content: &str, images: &[SavedImage]) {
        match role {
            "user" => {
                self.transcript.push_user(content);
                let missing = self.missing_media(images);
                if missing > 0 {
                    self.transcript.push_notice(format!(
                        "{missing} attached image{} no longer on disk; reopen the prompt from its file",
                        if missing == 1 { " is" } else { "s are" }
                    ));
                }
            }
            "assistant" => {
                self.transcript.push_assistant(content);
                self.transcript.end_stream();
            }
            "tool_call" => {
                let (name, arguments) = split_record(content);
                self.transcript.push_tool_call(name, arguments);
            }
            "tool_result" => {
                let (name, output) = split_record(content);
                self.transcript.push_tool_result(name, output, false);
            }
            "tool_error" => {
                let (name, output) = split_record(content);
                self.transcript.push_tool_result(name, output, true);
            }
            "error" => self.transcript.push_error(content),
            other => self.transcript.push_notice(format!("{other}: {content}")),
        }
    }

    /// How many of a row's images are no longer readable from the media store.
    pub(super) fn missing_media(&self, images: &[SavedImage]) -> usize {
        if images.is_empty() {
            return 0;
        }
        let Some(dir) = self.sessions.as_ref().and_then(SessionStore::media_dir) else {
            return 0;
        };
        images
            .iter()
            .filter(|image| SessionStore::image(&dir, image).is_none())
            .count()
    }
}
