//! Drawing the screen.
//!
//! One layout: the transcript viewport, the attachment line, the composer rule
//! and its text, the command list, and the two-line footer. Nothing here reads a
//! terminal or an event; [`draw`] takes the same [`App`] a test can build, which
//! is what lets the whole view be checked against a `TestBackend` buffer.

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Paragraph, Wrap};

use niki_render::{Glyphs, RenderedLine, SpanStyle};
use niki_tui_modals::ellipsize;
use niki_tui_themes::Palette;

use crate::app::App;
use crate::change::{self, Anchor, ChangeLine, Owner};
use crate::checks;
use crate::transcript::{Row, RowKind};
use crate::workspace::{
    AnchorState, Band, INSPECTOR_WIDTH, Inspector, Pane, RAIL_WIDTH, RailState, row_label_with,
    row_lines,
};

/// The composer's hint when nothing has been typed.
///
/// One short sentence with no key list: the keys live on the footer's hint row,
/// one line down, where they are legible at every width.
pub const PLACEHOLDER: &str = "Ask Niki to do anything";

/// `cwd` with the home directory collapsed to `~`.
///
/// The welcome block prints this instead of the absolute path so a checkout six
/// directories deep still leaves the command list on one screen.
fn display_dir(cwd: &str) -> String {
    display_dir_in(cwd, std::env::var("HOME").ok().as_deref())
}

/// [`display_dir`] with the home directory passed in, so a test does not have
/// to move the process environment.
fn display_dir_in(cwd: &str, home: Option<&str>) -> String {
    let path = std::path::Path::new(cwd);
    let Some(home) = home else {
        return cwd.to_owned();
    };
    let Ok(rest) = path.strip_prefix(home) else {
        return cwd.to_owned();
    };
    let rest = rest.display().to_string();
    if rest.is_empty() {
        "~".to_owned()
    } else {
        format!("~{}{rest}", std::path::MAIN_SEPARATOR)
    }
}

/// Paint the whole screen.
pub fn draw(frame: &mut Frame, app: &mut App) {
    app.hit = crate::app::HitAreas::default();
    let area = frame.area();
    frame.render_widget(Block::default().style(app.palette.canvas()), area);
    app.sync_turn_clock();

    let working = app.working_line();
    let areas = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(u16::from(working.is_some())),
        Constraint::Length(app.attachment_height()),
        Constraint::Length(app.composer_height()),
        Constraint::Length(app.completion_height()),
        Constraint::Length(2),
    ])
    .split(area);
    let [body, live, attachments, composer, completion, footer] =
        [areas[0], areas[1], areas[2], areas[3], areas[4], areas[5]];

    if app.workspace.open {
        draw_workspace(frame, app, body);
    } else {
        draw_transcript_if_any(frame, app, body);
    }
    if let Some(line) = working {
        draw_working(frame, app, live, &line);
    }
    draw_attachments(frame, app, attachments);
    let cursor = draw_composer(frame, app, composer);
    draw_completion(frame, app, completion);
    draw_footer(frame, app, footer);
    if let Some(overlay) = app.transcript_overlay.as_mut() {
        crate::transcript_overlay::draw(
            frame,
            area,
            overlay,
            app.transcript.rows(),
            app.palette,
            app.glyphs,
        );
    }
    // A modal owns the keys while it is open, so the composer cursor would be a
    // promise the screen cannot keep. The transcript overlay hides it too,
    // because the composer is not on screen.
    if let Some(modal) = &app.modal {
        modal.draw(frame, area, app.palette, app.glyphs);
    } else if app.transcript_overlay.is_none()
        && let Some(position) = cursor
    {
        frame.set_cursor_position(position);
    }
    adapt_colors(frame.buffer_mut(), app.color_depth, app.palette);
}

/// Repaint a finished frame for the terminal's colour depth.
///
/// Widgets paint in the palette's 24-bit colours; this is the one place that
/// knows the terminal may show fewer. With no colour, a cell whose background
/// was neither the window nor a panel was a highlight, so it keeps its meaning
/// in reverse video.
pub(crate) fn adapt_colors(
    buffer: &mut ratatui::buffer::Buffer,
    depth: niki_tui_themes::ColorDepth,
    palette: &niki_tui_themes::Palette,
) {
    use niki_tui_themes::ColorDepth;
    if depth == ColorDepth::TrueColor {
        return;
    }
    let plain = [
        Color::Reset,
        palette.background.color(),
        palette.panel.color(),
    ];
    for cell in &mut buffer.content {
        if depth == ColorDepth::None && !plain.contains(&cell.bg) {
            cell.modifier.insert(Modifier::REVERSED);
        }
        cell.fg = depth.adapt(cell.fg);
        cell.bg = depth.adapt(cell.bg);
        cell.underline_color = depth.adapt(cell.underline_color);
    }
}

/// The live turn row: an animated bullet, the heading, the clock and the way
/// out.
///
/// It sits directly above the composer, so the two things a person reaches for
/// while a turn runs — reading that it is alive and stopping it — are the same
/// place they are looking.
fn draw_working(frame: &mut Frame, app: &App, area: Rect, line: &str) {
    if area.is_empty() {
        return;
    }
    let palette = app.palette;
    let width = usize::from(area.width);
    let (glyph, rest) = line.split_at(line.chars().next().map_or(0, char::len_utf8));
    let (heading, clock) = match rest.split_once('(') {
        Some((heading, tail)) => (heading, Some(format!("({tail}"))),
        None => (rest, None),
    };
    let mut spans = vec![
        Span::styled(clip(glyph, width).0, palette.accent_style()),
        Span::styled(clip(heading, width).0, palette.body_style()),
    ];
    if let Some(clock) = clock {
        spans.push(Span::styled(clip(&clock, width).0, palette.muted_style()));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The attachment line: what the next prompt will carry, one row above the
/// composer rule.
///
/// It sits in a reserved row so attaching or dropping an image never moves the
/// composer under the cursor; the row collapses to zero when nothing is
/// attached.
fn draw_attachments(frame: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let Some(line) = app.attachment_line() else {
        return;
    };
    let width = usize::from(area.width);
    let text = clip(&line, width).0;
    let marker = "image: ";
    let row = Line::from(vec![
        Span::styled(clip(marker, width).0, app.palette.accent_style()),
        Span::styled(
            clip(&text, width.saturating_sub(marker.len())).0,
            app.palette.muted_style(),
        ),
    ]);
    frame.render_widget(Paragraph::new(row), area);
}

/// The workspace body: the panes the current width band can show.
///
/// The band is measured here, on the body the layout gave us, so a resize
/// changes the shape and nothing else: the draft, the row cursor, the pin and
/// the scroll anchor are untouched.
fn draw_workspace(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    app.workspace.band = Band::of(area.width);
    let rows = app.transcript.rows().len();
    app.workspace.clamp(rows);
    let maximized = app.workspace.maximized;
    if maximized {
        draw_inspector(frame, app, area);
        return;
    }
    match app.workspace.band {
        Band::Wide => {
            let rail_width = if app.workspace.rail_collapsed {
                0
            } else {
                RAIL_WIDTH.min(area.width / 3)
            };
            let inspector_width = if showing_file(app) {
                area.width / 2
            } else {
                INSPECTOR_WIDTH.min(area.width / 3).max(20)
            };
            let parts = Layout::horizontal([
                Constraint::Length(rail_width),
                Constraint::Min(1),
                Constraint::Length(inspector_width),
            ])
            .split(area);
            if rail_width > 0 {
                draw_rail(frame, app, parts[0]);
            }
            draw_conversation(frame, app, parts[1]);
            draw_inspector(frame, app, parts[2]);
        }
        Band::Medium => {
            let right = if app.workspace.focus == Pane::Rail {
                RAIL_WIDTH
            } else if showing_file(app) {
                area.width / 2
            } else {
                INSPECTOR_WIDTH
            }
            .min(area.width.saturating_sub(20));
            if right == 0 {
                draw_conversation(frame, app, area);
                return;
            }
            let parts =
                Layout::horizontal([Constraint::Min(1), Constraint::Length(right)]).split(area);
            draw_conversation(frame, app, parts[0]);
            if app.workspace.focus == Pane::Rail {
                draw_rail(frame, app, parts[1]);
            } else {
                draw_inspector(frame, app, parts[1]);
            }
        }
        Band::Narrow => {
            if app.workspace.inspector_open {
                draw_inspector(frame, app, area);
            } else {
                draw_conversation(frame, app, area);
            }
        }
    }
}

/// A bordered pane. The accent marks the pane the inspection keys address; an
/// unfocused pane keeps the ordinary border and a quieter title.
fn pane(frame: &mut Frame, app: &App, area: Rect, title: String, focused: bool) -> Rect {
    let style = if focused {
        app.palette.accent_style()
    } else {
        app.palette.border_style()
    };
    let block = Block::bordered()
        .border_set(app.glyphs.border())
        .border_style(style)
        .style(app.palette.panel_style())
        .title(Line::from(Span::styled(
            title,
            if focused {
                app.palette.accent_style()
            } else {
                app.palette.muted_style()
            },
        )));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    inner
}

fn draw_conversation(frame: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.workspace.focus == Pane::Conversation;
    let title = match app.workspace.selected {
        Some(index) => match app.transcript.rows().get(index) {
            Some(row) => row_label_with(index, row, app.separator()),
            None => "Conversation".to_owned(),
        },
        None => "Conversation".to_owned(),
    };
    let inner = pane(frame, app, area, title, focused);
    if inner.is_empty() {
        return;
    }
    draw_transcript_if_any(frame, app, inner);
}

fn draw_rail(frame: &mut Frame, app: &App, area: Rect) {
    let focused = app.workspace.focus == Pane::Rail;
    let inner = pane(frame, app, area, "Sessions".to_owned(), focused);
    if inner.is_empty() {
        return;
    }
    let width = usize::from(inner.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    if app.workspace.rail.is_empty() {
        lines.push(Line::from(Span::styled(
            "no sessions saved yet",
            app.palette.muted_style(),
        )));
    }
    for (index, entry) in app.workspace.rail.iter().enumerate() {
        let chosen = index == app.workspace.rail_selected;
        // A focused pane uses the accent; an unfocused one keeps a quieter
        // marker, so two panes can hold a selection without looking alike.
        let (marker, style) = if chosen && focused {
            ("> ", app.palette.accent_style())
        } else if chosen {
            let marker = if app.glyphs.is_ascii() { "o " } else { "· " };
            (marker, app.palette.body_style())
        } else {
            ("  ", app.palette.muted_style())
        };
        lines.push(Line::from(vec![
            Span::styled(marker.to_owned(), style),
            Span::styled(clip(&entry.title, width.saturating_sub(2)).0, style),
        ]));
        let word = entry.state.word();
        let detail = match &word {
            Some(word) => format!("{word} · {}", entry.cwd),
            None => entry.cwd.clone(),
        };
        let detail_style = match entry.state {
            RailState::Waiting(_) | RailState::Unfinished(_) => app.palette.accent_style(),
            RailState::Failed => app.palette.error_style(),
            _ => app.palette.muted_style(),
        };
        lines.push(Line::from(Span::styled(
            format!("  {}", clip(&detail, width.saturating_sub(2)).0),
            detail_style,
        )));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

/// Whether the inspector is showing a file, which gets half the body so code
/// is readable beside the conversation.
fn showing_file(app: &App) -> bool {
    app.workspace.inspector == Inspector::File && app.workspace.inspector_open
}

fn draw_inspector(frame: &mut Frame, app: &mut App, area: Rect) {
    app.hit.inspector = Some(area);
    if app.workspace.inspector == Inspector::File {
        let height = usize::from(area.height.saturating_sub(3));
        if let Some(view) = app.workspace.file_view.as_mut() {
            view.settle(height);
        }
    }
    let app: &App = app;
    let focused = app.workspace.focus == Pane::Inspector;
    let pinned = app.workspace.pinned;
    let title = if app.workspace.inspector == Inspector::Changes {
        let mut title = format!(
            "Inspector{}{}",
            app.separator(),
            app.workspace.scope.label()
        );
        if let Some(changes) = app.changes() {
            let state = app.workspace.anchor_state(changes);
            if !matches!(state, AnchorState::None) {
                title.push_str(&format!("{}{}", app.separator(), state.word()));
            }
        }
        title
    } else if app.workspace.inspector == Inspector::Checks {
        format!("Checks{}{}", app.separator(), app.checks().len())
    } else if app.workspace.inspector == Inspector::Processes {
        format!("Processes{}{}", app.separator(), app.process_list().len())
    } else if app.workspace.inspector == Inspector::File {
        match app.workspace.file_view.as_ref() {
            Some(view) => match view.line {
                Some(line) => format!("File{}{}:{line}", app.separator(), view.path),
                None => format!("File{}{}", app.separator(), view.path),
            },
            None => "File".to_owned(),
        }
    } else if pinned.is_some() {
        if app.glyphs.is_ascii() {
            "Inspector | pinned".to_owned()
        } else {
            "Inspector · pinned".to_owned()
        }
    } else {
        "Inspector".to_owned()
    };
    let inner = pane(frame, app, area, title, focused);
    if inner.is_empty() {
        return;
    }
    if app.workspace.inspector == Inspector::Changes {
        draw_changes(frame, app, inner);
        return;
    }
    if app.workspace.inspector == Inspector::Checks {
        draw_checks(frame, app, inner, focused);
        return;
    }
    if app.workspace.inspector == Inspector::Processes {
        draw_processes(frame, app, inner, focused);
        return;
    }
    if app.workspace.inspector == Inspector::File {
        draw_file(frame, app, inner);
        return;
    }
    let Some(index) = app.workspace.inspected() else {
        let lines = vec![
            Line::from(Span::styled("Nothing selected.", app.palette.body_style())),
            Line::from(Span::styled(
                "up and down choose a row; f7 inspects it, f8 pins it, f9 puts it in the draft",
                app.palette.muted_style(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(app.palette.canvas())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    };
    let Some(row) = app.transcript.rows().get(index) else {
        return;
    };
    let mut lines = vec![Line::from(Span::styled(
        row_label_with(index, row, app.separator()),
        app.palette.accent_style(),
    ))];
    if pinned == Some(index) {
        lines.push(Line::from(Span::styled(
            "pinned: new output will not move this view",
            app.palette.muted_style(),
        )));
    }
    lines.push(Line::default());
    let body = match row.kind {
        RowKind::Error | RowKind::SummaryFailed => app.palette.error_style(),
        RowKind::ToolResult => app.palette.ok_style(),
        _ => app.palette.body_style(),
    };
    lines.extend(
        row_lines(row)
            .into_iter()
            .map(|line| Line::from(Span::styled(line, body))),
    );
    frame.render_widget(
        Paragraph::new(lines)
            .style(app.palette.canvas())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// The file inspector: a gutter of line numbers, the file's lines, and the
/// referenced line marked. A file that could not be shown is its reason.
fn draw_file(frame: &mut Frame, app: &App, inner: Rect) {
    let palette = app.palette;
    let Some(view) = app.workspace.file_view.as_ref() else {
        return;
    };
    let mut lines = Vec::new();
    if let Some(problem) = &view.problem {
        let style = if view.lines.is_empty() {
            palette.error_style()
        } else {
            palette.muted_style()
        };
        lines.push(Line::from(Span::styled(problem.clone(), style)));
    }
    if view.lines.is_empty() {
        lines.push(Line::from(Span::styled(
            "esc goes back to the conversation",
            palette.muted_style(),
        )));
        frame.render_widget(
            Paragraph::new(lines)
                .style(palette.canvas())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let gutter = view.lines.len().to_string().len();
    let width = usize::from(inner.width);
    let room = usize::from(inner.height).saturating_sub(lines.len());
    for (index, text) in view.lines.iter().enumerate().skip(view.scroll).take(room) {
        let number = index + 1;
        let marked = view.line == Some(number);
        let mark = if marked {
            if app.glyphs.is_ascii() { ">" } else { "›" }
        } else {
            " "
        };
        let gutter_text = format!("{mark}{number:>gutter$} ");
        let rest = width.saturating_sub(gutter + 2);
        let body: String = clip_to_width(text, rest);
        let (gutter_style, body_style) = if marked {
            (palette.accent_style(), palette.accent_style())
        } else {
            (palette.muted_style(), palette.body_style())
        };
        lines.push(Line::from(vec![
            Span::styled(gutter_text, gutter_style),
            Span::styled(body, body_style),
        ]));
    }
    frame.render_widget(Paragraph::new(lines).style(palette.canvas()), inner);
}

/// The longest prefix of `text` that fits in `width` cells.
fn clip_to_width(text: &str, width: usize) -> String {
    let mut used = 0;
    let mut out = String::new();
    for character in text.chars() {
        let cell = niki_render::display_width(character.encode_utf8(&mut [0; 4]));
        if used + cell > width {
            break;
        }
        used += cell;
        out.push(character);
    }
    out
}

/// The checks pane: one line per shell call, then the selected result.
///
/// The badge is read from the recorded process outcome, never from the output
/// text. A check older than a later file edit keeps its line and adds `stale`,
/// so a passing old run cannot be mistaken for evidence about the current tree.
fn draw_checks(frame: &mut Frame, app: &App, inner: Rect, focused: bool) {
    let records = app.checks();
    if records.is_empty() {
        let lines = vec![
            Line::from(Span::styled("No checks yet.", app.palette.body_style())),
            Line::from(Span::styled(
                "a shell tool call adds one; f9 puts the selected check in the draft",
                app.palette.muted_style(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(app.palette.canvas())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let current = app.edit_serial();
    let selected = app.workspace.check_selected.min(records.len() - 1);
    let width = usize::from(inner.width);
    let mut lines = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let chosen = index == selected;
        let (marker, marker_style) = if chosen && focused {
            ("> ", app.palette.accent_style())
        } else if chosen {
            let marker = if app.glyphs.is_ascii() { "o " } else { "· " };
            (marker, app.palette.body_style())
        } else {
            ("  ", app.palette.muted_style())
        };
        let style = if record.stale_at(current) {
            app.palette.muted_style()
        } else if matches!(record.exit, checks::CheckExit::Exited(0)) {
            app.palette.ok_style()
        } else {
            app.palette.error_style()
        };
        let badge = record.badge(current);
        let command = clip(&record.command, width.saturating_sub(badge.len() + 3)).0;
        lines.push(Line::from(vec![
            Span::styled(marker.to_owned(), marker_style),
            Span::styled(badge, style),
            Span::styled(format!(" {command}"), app.palette.body_style()),
        ]));
    }
    lines.push(Line::default());
    if let Some(record) = records.get(selected) {
        for line in record
            .detail_lines(current)
            .into_iter()
            .skip(app.workspace.checks_scroll)
        {
            lines.push(Line::from(Span::styled(line, app.palette.body_style())));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(app.palette.canvas())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// The processes pane: one line per background process, then its bounded
/// stdout and stderr tails. A tail keeps its truncation marker from the
/// registry, so a short log is never mistaken for the whole stream.
fn draw_processes(frame: &mut Frame, app: &App, inner: Rect, focused: bool) {
    let listed = app.process_list();
    if listed.is_empty() {
        let lines = vec![
            Line::from(Span::styled(
                "No background processes.",
                app.palette.body_style(),
            )),
            Line::from(Span::styled(
                "a turn starts one with `background: true` on the shell tool",
                app.palette.muted_style(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(app.palette.canvas())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    }
    let selected = app.workspace.process_selected.min(listed.len() - 1);
    let width = usize::from(inner.width);
    let mut lines = Vec::new();
    for (index, info) in listed.iter().enumerate() {
        let chosen = index == selected;
        let (marker, marker_style) = if chosen && focused {
            ("> ", app.palette.accent_style())
        } else if chosen {
            let marker = if app.glyphs.is_ascii() { "o " } else { "· " };
            (marker, app.palette.body_style())
        } else {
            ("  ", app.palette.muted_style())
        };
        let state = info.state.label();
        let style = match info.state {
            niki_tools::ProcessState::Running => app.palette.accent_style(),
            niki_tools::ProcessState::Exited(0) => app.palette.ok_style(),
            niki_tools::ProcessState::Exited(_) | niki_tools::ProcessState::Signalled => {
                app.palette.error_style()
            }
        };
        let command = clip(&info.command, width.saturating_sub(state.len() + 3)).0;
        lines.push(Line::from(vec![
            Span::styled(marker.to_owned(), marker_style),
            Span::styled(format!("{state} "), style),
            Span::styled(info.id.to_string(), app.palette.muted_style()),
            Span::styled(format!(" {command}"), app.palette.body_style()),
        ]));
    }
    lines.push(Line::default());
    if let Some(info) = listed.get(selected) {
        for line in checks::process_detail(info)
            .into_iter()
            .skip(app.workspace.processes_scroll)
        {
            lines.push(Line::from(Span::styled(line, app.palette.body_style())));
        }
    }
    frame.render_widget(
        Paragraph::new(lines)
            .style(app.palette.canvas())
            .wrap(Wrap { trim: false }),
        inner,
    );
}

/// The change view: a pinned-status line, then files, hunks and their lines.
///
/// The list comes from [`change::view_lines`], the same data the scroll bound
/// counts, so PageDown never moves past what was drawn. A file heading names
/// the owner word the evidence proves; a hunk the person pinned keeps a `*`
/// marker even after the cursor moves, and a moved hunk says where it went.
fn draw_changes(frame: &mut Frame, app: &App, inner: Rect) {
    let Some(changes) = app.changes() else {
        let lines = vec![
            Line::from(Span::styled(
                "No change view collected.",
                app.palette.body_style(),
            )),
            Line::from(Span::styled(
                "f4 collects this turn's edits; f3 switches to the working tree",
                app.palette.muted_style(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(app.palette.canvas())
                .wrap(Wrap { trim: false }),
            inner,
        );
        return;
    };

    let mut body = inner;
    let state = app.workspace.anchor_state(changes);
    if !matches!(state, AnchorState::None) {
        let status = match &state {
            AnchorState::Fresh(anchor) => {
                format!("pinned {} (fresh)", anchor.range_label())
            }
            AnchorState::Moved(current) => format!(
                "pinned hunk moved to {}; it was not retargeted",
                current.range_label()
            ),
            AnchorState::Stale => "the pinned hunk's text changed; f8 re-pins".to_owned(),
            AnchorState::Gone => "the pinned file left this view; f3 switches scope".to_owned(),
            AnchorState::None => String::new(),
        };
        let style = match state {
            AnchorState::Fresh(_) => app.palette.ok_style(),
            AnchorState::Moved(_) => app.palette.accent_style(),
            AnchorState::Stale | AnchorState::Gone => app.palette.error_style(),
            AnchorState::None => app.palette.muted_style(),
        };
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(status, style))).style(app.palette.canvas()),
            Rect { height: 1, ..inner },
        );
        body = Rect {
            y: inner.y + 1,
            height: inner.height.saturating_sub(1),
            ..inner
        };
    }
    if body.is_empty() {
        return;
    }

    if changes.entries.is_empty() {
        let note = match changes.scope {
            crate::change::Scope::ThisTurn => "this turn has not written a file yet",
            crate::change::Scope::WorkingTree => "the working tree is clean",
            crate::change::Scope::AllFiles => "git lists no files under this root",
        };
        let lines = vec![
            Line::from(Span::styled(note, app.palette.body_style())),
            Line::from(Span::styled(
                "f3 switches scope; f7 collects again",
                app.palette.muted_style(),
            )),
        ];
        frame.render_widget(
            Paragraph::new(lines)
                .style(app.palette.canvas())
                .wrap(Wrap { trim: false }),
            body,
        );
        return;
    }

    let width = usize::from(body.width);
    let mut lines: Vec<Line<'static>> = Vec::new();
    for line in change::view_lines(changes) {
        match line {
            ChangeLine::File { entry } => {
                let file = &changes.entries[entry];
                if changes.scope == crate::change::Scope::AllFiles && file.hunks.is_empty() {
                    // The all-files list is a file list: a path with no owner
                    // claim, because nothing has been read yet. The cursor
                    // marker is the only thing that moves.
                    let selected = entry == app.workspace.file;
                    let marker = if selected { "> " } else { "  " };
                    let style = if selected {
                        app.palette.accent_style()
                    } else {
                        app.palette.body_style().add_modifier(Modifier::BOLD)
                    };
                    lines.push(Line::from(vec![
                        Span::styled(marker.to_owned(), style),
                        Span::styled(clip(&file.path, width.saturating_sub(2)).0, style),
                    ]));
                    continue;
                }
                let owner_style = match file.owner {
                    Owner::Agent => app.palette.ok_style(),
                    Owner::PreExisting => app.palette.muted_style(),
                    Owner::Mixed => app.palette.body_style(),
                    Owner::Unknown => app.palette.error_style(),
                };
                let path_width = width.saturating_sub(owner_style_width(&file.owner));
                lines.push(Line::from(vec![
                    Span::styled(
                        clip(&file.path, path_width).0,
                        app.palette.body_style().add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        format!(
                            "  {} +{} -{}",
                            file.owner.word(),
                            file.additions,
                            file.deletions
                        ),
                        owner_style,
                    ),
                ]));
            }
            ChangeLine::Note { entry } => {
                if let Some(note) = &changes.entries[entry].note {
                    lines.push(Line::from(Span::styled(
                        format!("  {note}"),
                        app.palette.muted_style(),
                    )));
                }
            }
            ChangeLine::Hunk { entry, hunk } => {
                let file = &changes.entries[entry];
                let change = &file.hunks[hunk];
                let current = Anchor::of(&file.path, &change.hunk);
                let selected = (entry, hunk) == (app.workspace.file, app.workspace.hunk);
                let pinned = app
                    .workspace
                    .anchor
                    .as_ref()
                    .is_some_and(|anchor| anchor.same_hunk(&current));
                let marker = match (selected, pinned) {
                    (true, true) => "*>",
                    (true, false) => "> ",
                    (false, true) => "* ",
                    (false, false) => "  ",
                };
                let style = if selected {
                    app.palette.accent_style()
                } else {
                    app.palette.muted_style()
                };
                lines.push(Line::from(vec![
                    Span::styled(marker.to_owned(), style),
                    Span::styled(
                        format!(
                            "{}  {}",
                            change::hunk_label(&change.hunk),
                            change.owner.word()
                        ),
                        style,
                    ),
                ]));
            }
            ChangeLine::Body { entry, hunk, line } => {
                let diff_line = &changes.entries[entry].hunks[hunk].hunk.lines[line];
                let (sign, style) = match diff_line.kind {
                    niki_render::DiffKind::Add => ('+', app.palette.ok_style()),
                    niki_render::DiffKind::Remove => ('-', app.palette.error_style()),
                    niki_render::DiffKind::Context => (' ', app.palette.muted_style()),
                };
                let number = diff_line
                    .new_no
                    .map_or_else(String::new, |number| number.to_string());
                lines.push(Line::from(vec![
                    Span::styled(format!("{number:>4} "), app.palette.muted_style()),
                    Span::styled(format!("{sign}{}", diff_line.text), style),
                ]));
            }
            ChangeLine::Gap => lines.push(Line::default()),
            ChangeLine::Withheld => {
                if let Some(withheld) = &changes.withheld {
                    lines.push(Line::from(Span::styled(
                        withheld.clone(),
                        app.palette.muted_style(),
                    )));
                }
            }
        }
    }
    let max_top = lines.len().saturating_sub(1);
    let top = app.workspace.scroll.min(max_top);
    frame.render_widget(
        Paragraph::new(lines)
            .style(app.palette.canvas())
            .wrap(Wrap { trim: false })
            .scroll((top as u16, 0)),
        body,
    );
}

/// A rough cell budget for the owner word and counts after a file path.
fn owner_style_width(owner: &Owner) -> usize {
    owner.word().len() + 8
}

fn draw_transcript_if_any(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let height = usize::from(area.height);
    app.page = height;
    if !app.transcript.has_conversation() && app.status.turn == crate::status::TurnState::Idle {
        draw_welcome(frame, app, area);
        return;
    }
    draw_transcript(frame, app, area);
}

/// The first screen in a fresh session: what this is, where it is rooted, and
/// the commands worth knowing first.
///
/// The shape is the one a person already knows from other terminal agents: a
/// `>_` mark, the product and its version, the home-relative directory, then a
/// single sentence introducing the command list. No tagline — the footer and
/// the site carry the positioning, and prose there would push the commands off
/// a small screen.
///
/// Notices — a trust warning, say — are drawn beneath the welcome instead of
/// replacing it. With the `welcome` effect off the notices stand alone; the
/// footer still carries the model, mode and directory.
fn draw_welcome(frame: &mut Frame, app: &App, area: Rect) {
    let palette = app.palette;
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    if !app.effects.welcome {
        let lines = notice_lines(app, width);
        frame.render_widget(Paragraph::new(lines).style(palette.canvas()), area);
        return;
    }
    let mut lines: Vec<Line<'static>> = Vec::new();

    lines.push(Line::default());
    // The three title spans share the width in order, so a narrow terminal
    // loses the version before it loses the name.
    let mark = ellipsize("  >_ ", width);
    let name = ellipsize(
        "NIKI AGENT",
        width.saturating_sub(niki_render::display_width(&mark)),
    );
    let version = format!(" (v{})", env!("CARGO_PKG_VERSION"));
    let used = niki_render::display_width(&mark) + niki_render::display_width(&name);
    let version = ellipsize(&version, width.saturating_sub(used));
    lines.push(Line::from(vec![
        Span::styled(mark, palette.accent_style()),
        Span::styled(name, palette.body_style()),
        Span::styled(version, palette.muted_style()),
    ]));
    lines.push(Line::from(Span::styled(
        ellipsize(&format!("     {}", display_dir(&app.status.cwd)), width),
        palette.muted_style(),
    )));
    if app.status.mode == niki_policy::Mode::Yolo {
        lines.push(Line::from(vec![
            Span::styled(clip("  permissions: ", width).0, palette.muted_style()),
            Span::styled(clip("YOLO mode", width).0, palette.error_style()),
        ]));
    }
    lines.push(Line::default());
    // The sentence wraps at word boundaries: a terminal too narrow for it shows
    // every word rather than a line cut mid-word at the right edge.
    for chunk in niki_render::wrap(
        "To get started, describe a task or try one of these commands:",
        width.saturating_sub(2).max(1),
    ) {
        lines.push(Line::from(Span::styled(
            format!("  {chunk}"),
            palette.muted_style(),
        )));
    }
    lines.push(Line::default());
    for (command, summary) in [
        ("/init", "write an AGENTS.md for this repository"),
        ("/status", "model, mode, session and token usage"),
        ("/model", "choose a model"),
        ("/theme", "choose a palette"),
        ("/help", "every command and key binding"),
    ] {
        let key = format!("  {command}");
        let room = width.saturating_sub(niki_render::display_width(&key));
        lines.push(Line::from(vec![
            Span::styled(key, palette.accent_style()),
            Span::styled(
                ellipsize(&format!(" - {summary}"), room),
                palette.muted_style(),
            ),
        ]));
    }

    lines.push(Line::default());
    for chunk in niki_render::wrap(
        "New here? /tour maps the workspace · /whats-new lists this release",
        width.saturating_sub(2).max(1),
    ) {
        lines.push(Line::from(Span::styled(
            format!("  {chunk}"),
            palette.muted_style(),
        )));
    }

    lines.push(Line::default());
    for chunk in niki_render::wrap(
        "While a turn runs: F4 changes · F3 scope · F11 checks · F12 processes",
        width.saturating_sub(2).max(1),
    ) {
        lines.push(Line::from(Span::styled(
            format!("  {chunk}"),
            palette.muted_style(),
        )));
    }

    // A notice is the app talking, not the person, so it sits under the welcome
    // rather than replacing it: a trust warning must not be the first screen.
    let notices = notice_lines(app, width);
    if !notices.is_empty() {
        lines.push(Line::default());
        lines.extend(notices);
    }

    lines.truncate(height);
    frame.render_widget(Paragraph::new(lines).style(palette.canvas()), area);
}

/// The `- ` notice rows, wrapped to `width`.
fn notice_lines(app: &App, width: usize) -> Vec<Line<'static>> {
    let palette = app.palette;
    let mut lines = Vec::new();
    for row in app.transcript.rows() {
        if row.kind != RowKind::Notice {
            continue;
        }
        for (index, chunk) in niki_render::wrap(&row.text, width.saturating_sub(2).max(1))
            .into_iter()
            .enumerate()
        {
            let lead = if index == 0 { "- " } else { "  " };
            lines.push(Line::from(vec![
                Span::styled(lead.to_owned(), palette.muted_style()),
                Span::styled(chunk, palette.muted_style()),
            ]));
        }
    }
    lines
}

fn draw_transcript(frame: &mut Frame, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let width = usize::from(area.width);
    let height = usize::from(area.height);
    app.page = height;
    let palette = app.palette;
    let marks = app.marks();
    let expanded = app.tools_expanded();
    let working = app.status.turn == crate::status::TurnState::Working;
    let rows = app.transcript.rows();
    let last = rows.len().saturating_sub(1);
    let activity = app.activity_glyph();
    // Only the last row while it is a running tool call animates. Everything
    // else is stable text the cache may keep.
    let running = (working && last < rows.len() && rows[last].kind == RowKind::ToolCall)
        .then_some((last, activity));
    let queued: Vec<Vec<Line<'static>>> = app
        .queued()
        .iter()
        .map(|prompt| queued_lines(prompt, width, palette))
        .collect();
    let mut layout = TranscriptLayout {
        transcript: &app.transcript,
        cache: &mut app.transcript_cache,
        width,
        expanded,
        glyphs: marks,
        palette,
        running,
        queued,
    };
    let total = layout.total();
    app.scroll.clamp(total, height);
    let start = app.scroll.start(total, height);
    let visible = layout.window(start, height);
    app.hit.transcript = Some(area);
    app.hit.lines = visible
        .iter()
        .map(|line| {
            line.spans
                .iter()
                .map(|span| span.content.as_ref())
                .collect::<String>()
        })
        .collect();
    let paragraph = Paragraph::new(visible).style(palette.canvas());
    frame.render_widget(paragraph, area);
}

/// A row's identity for the wrapped-line count, cheap enough to keep per row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    kind: RowKind,
    title_len: u32,
    text_len: u32,
    rendered_len: u32,
}

impl Fingerprint {
    fn of(row: &Row) -> Self {
        Self {
            kind: row.kind,
            title_len: u32::try_from(row.title.as_ref().map_or(0, String::len)).unwrap_or(u32::MAX),
            text_len: u32::try_from(row.text.len()).unwrap_or(u32::MAX),
            rendered_len: u32::try_from(row.rendered.as_ref().map_or(0, Vec::len))
                .unwrap_or(u32::MAX),
        }
    }
}

/// The per-frame inputs a cached line set depends on.
#[derive(Debug, Clone, Copy)]
struct Paint {
    width: usize,
    glyphs: Glyphs,
    palette: &'static Palette,
    running: Option<(usize, char)>,
}

/// One row's wrapped line count at the cache width.
#[derive(Debug, Clone, Copy)]
struct CountedRow {
    fingerprint: Fingerprint,
    lines: u32,
}

/// A row whose wrapped lines are held, one of the rows near the viewport.
#[derive(Debug)]
struct VisibleRow {
    index: usize,
    fingerprint: Fingerprint,
    used: u64,
    lines: Vec<Line<'static>>,
}

/// One painted segment: a counted row, or the fold notice before a run.
#[derive(Debug, Clone, Copy)]
struct Segment {
    /// Index of the segment's first line (the separator, when it has one).
    start: usize,
    /// Row index, or `usize::MAX` for a fold notice.
    row: usize,
    /// Whether a separator line precedes the segment.
    blank: bool,
    /// Lines the segment contributes, not counting the separator.
    len: usize,
    /// For a notice, how many rows the fold hides.
    hidden: usize,
}

/// Rows a frame keeps wrapped lines for beyond the screen.
///
/// The transcript is unbounded, but the lines a person can see are not:
/// keeping only a window of wrapped rows means a 100,000-row session costs a
/// few megabytes of counts rather than tens of megabytes of strings.
const VISIBLE_ROWS: usize = 192;

/// Wrapped row counts and a bounded line cache, reused across frames.
///
/// Wrapping every row on every frame is quadratic in the conversation: at
/// 100,000 replayed rows a viewport move cost about 90 ms. Every row's wrapped
/// line count is kept, so the offset of any line is known; only the rows on
/// screen have their strings built. The transcript only grows at the end, so an
/// append counts the new rows and keeps every earlier entry; a streaming answer
/// changes the last row alone. The epoch covers `truncate`, `fold` and `clear`,
/// where an index may name a different row than the cache remembers.
#[derive(Debug, Default)]
pub(crate) struct TranscriptCache {
    width: usize,
    glyphs: Option<Glyphs>,
    palette: Option<&'static Palette>,
    epoch: u64,
    rows: Vec<CountedRow>,
    visible: Vec<VisibleRow>,
    visible_tick: u64,
    segments: Vec<Segment>,
    /// Rows the segment table covers; `usize::MAX` forces a rebuild.
    planned: usize,
    planned_expanded: bool,
    total: usize,
}

impl TranscriptCache {
    fn sync(
        &mut self,
        transcript: &crate::transcript::Transcript,
        width: usize,
        glyphs: Glyphs,
        palette: &'static Palette,
        expanded: bool,
        running: Option<(usize, char)>,
    ) {
        let width_stale =
            self.width != width || self.glyphs != Some(glyphs) || self.epoch != transcript.epoch();
        if width_stale {
            self.width = width;
            self.glyphs = Some(glyphs);
            self.rows.clear();
            self.visible.clear();
            self.segments.clear();
            self.planned = usize::MAX;
            self.total = 0;
        }
        if !self.palette.is_some_and(|held| std::ptr::eq(held, palette)) {
            // Styles ride on the cached lines, so a palette switch must drop
            // them. Counts do not depend on colour.
            self.visible.clear();
            self.palette = Some(palette);
        }
        self.epoch = transcript.epoch();
        let rows = transcript.rows();
        if self.rows.len() > rows.len() {
            self.rows.truncate(rows.len());
            self.visible.retain(|row| row.index < rows.len());
            self.planned = usize::MAX;
        }
        // Only appended rows and the streaming last row can differ from what
        // was counted: every earlier row is immutable until the epoch moves.
        let from = self.rows.len();
        for row in rows.iter().skip(from) {
            self.rows.push(count_row(row, width, glyphs));
        }
        if let Some((at, _)) = running {
            self.invalidate_visible(at);
        }
        if from == rows.len() && !rows.is_empty() {
            let last = rows.len() - 1;
            let fingerprint = Fingerprint::of(&rows[last]);
            if self.rows[last].fingerprint != fingerprint {
                self.rows[last] = count_row(&rows[last], width, glyphs);
                self.invalidate_visible(last);
            }
        }
        self.plan(expanded);
    }

    fn invalidate_visible(&mut self, index: usize) {
        self.visible.retain(|row| row.index != index);
    }

    /// Keep the segment table in step with the rows that were just counted.
    fn plan(&mut self, expanded: bool) {
        let len = self.rows.len();
        if self.planned == usize::MAX || self.planned_expanded != expanded || self.planned > len {
            self.rebuild(expanded);
            return;
        }
        if self.planned < len {
            let appended_tool = self.rows[self.planned..]
                .iter()
                .any(|row| is_tool_row(row.fingerprint.kind));
            if !expanded && appended_tool {
                // A growing run can move the fold notice and hide earlier rows,
                // so the offsets before it cannot be extended in place.
                self.rebuild(expanded);
                return;
            }
            self.extend();
            return;
        }
        // Same rows: streaming may have changed the last row's line count. Its
        // segment is always the last one painted.
        if len > 0 {
            let last = len - 1;
            let new_len = self.rows[last].lines as usize;
            if let Some(segment) = self.segments.last_mut()
                && segment.row == last
                && segment.len != new_len
            {
                self.total = self.total - segment.len + new_len;
                segment.len = new_len;
            }
        }
    }

    fn extend(&mut self) {
        let mut offset = self.total;
        let mut emitted = !self.segments.is_empty();
        for index in self.planned..self.rows.len() {
            let len = self.rows[index].lines as usize;
            let blank = emitted;
            self.segments.push(Segment {
                start: offset,
                row: index,
                blank,
                len,
                hidden: 0,
            });
            offset += usize::from(blank) + len;
            emitted = true;
        }
        self.total = offset;
        self.planned = self.rows.len();
    }

    fn rebuild(&mut self, expanded: bool) {
        self.segments.clear();
        let mut offset = 0usize;
        let mut hidden = 0usize;
        let mut emitted = false;
        for index in 0..self.rows.len() {
            let kind = self.rows[index].fingerprint.kind;
            if hidden == 0 && is_tool_row(kind) && !expanded {
                let run = self.rows[index..]
                    .iter()
                    .take_while(|row| is_tool_row(row.fingerprint.kind))
                    .count();
                if run > TOOL_ROWS_SHOWN {
                    hidden = run - TOOL_ROWS_SHOWN;
                    let blank = emitted;
                    self.segments.push(Segment {
                        start: offset,
                        row: usize::MAX,
                        blank,
                        len: 1,
                        hidden,
                    });
                    offset += usize::from(blank) + 1;
                    emitted = true;
                }
            }
            if hidden > 0 && is_tool_row(kind) {
                hidden -= 1;
                continue;
            }
            hidden = 0;
            let len = self.rows[index].lines as usize;
            let blank = emitted;
            self.segments.push(Segment {
                start: offset,
                row: index,
                blank,
                len,
                hidden: 0,
            });
            offset += usize::from(blank) + len;
            emitted = true;
        }
        self.total = offset;
        self.planned = self.rows.len();
        self.planned_expanded = expanded;
    }

    /// Painted lines, queued prompts included.
    fn total_lines(&self, queued: &[Vec<Line<'static>>]) -> usize {
        let mut total = self.total;
        let mut emitted = !self.segments.is_empty();
        for lines in queued {
            total += usize::from(emitted) + lines.len();
            emitted = true;
        }
        total
    }

    /// The painted lines from `start`, at most `height`, queued prompts
    /// included. Only these lines are built.
    fn window(
        &mut self,
        rows: &[Row],
        queued: &[Vec<Line<'static>>],
        paint: Paint,
        start: usize,
        height: usize,
    ) -> Vec<Line<'static>> {
        let end = start.saturating_add(height);
        let mut out = Vec::with_capacity(height);
        let first = self.segments.partition_point(|segment| {
            segment.start + usize::from(segment.blank) + segment.len <= start
        });
        for position in first..self.segments.len() {
            let segment = self.segments[position];
            if segment.start >= end {
                break;
            }
            let mut at = segment.start;
            if segment.blank {
                if (start..end).contains(&at) {
                    out.push(Line::default());
                }
                at += 1;
            }
            if segment.row == usize::MAX {
                if (start..end).contains(&at) {
                    out.push(notice_line(segment.hidden, paint.width, paint.palette));
                }
                at += 1;
            } else {
                let lines = self.visible_lines(rows, segment.row, paint);
                for line in lines {
                    if (start..end).contains(&at) {
                        out.push(line.clone());
                    }
                    at += 1;
                }
            }
            if at >= end {
                break;
            }
        }
        let mut at = self.total;
        let mut emitted = !self.segments.is_empty();
        for lines in queued {
            if emitted {
                if (start..end).contains(&at) {
                    out.push(Line::default());
                }
                at += 1;
            }
            for line in lines {
                if (start..end).contains(&at) {
                    out.push(line.clone());
                }
                at += 1;
            }
            emitted = true;
            if at >= end {
                break;
            }
        }
        out
    }

    /// The wrapped lines for one row, building them on a miss.
    fn visible_lines(&mut self, rows: &[Row], index: usize, paint: Paint) -> &[Line<'static>] {
        let Paint {
            width,
            glyphs,
            palette,
            running,
        } = paint;
        let fingerprint = self.rows[index].fingerprint;
        if let Some(position) = self
            .visible
            .iter()
            .position(|row| row.index == index && row.fingerprint == fingerprint)
        {
            self.visible_tick = self.visible_tick.wrapping_add(1);
            let used = self.visible_tick;
            self.visible[position].used = used;
            return &self.visible[position].lines;
        }
        let activity = running
            .filter(|(at, _)| *at == index)
            .map(|(_, glyph)| glyph);
        let lines = render_row(&rows[index], width, glyphs, palette, activity);
        self.visible_tick = self.visible_tick.wrapping_add(1);
        let used = self.visible_tick;
        if self.visible.len() >= VISIBLE_ROWS
            && let Some((position, _)) = self
                .visible
                .iter()
                .enumerate()
                .min_by_key(|(_, row)| row.used)
        {
            self.visible.swap_remove(position);
        }
        self.visible.push(VisibleRow {
            index,
            fingerprint,
            used,
            lines,
        });
        &self.visible.last().expect("just pushed").lines
    }
}

/// One frame's view over the cached rows.
struct TranscriptLayout<'a> {
    transcript: &'a crate::transcript::Transcript,
    cache: &'a mut TranscriptCache,
    width: usize,
    expanded: bool,
    glyphs: Glyphs,
    palette: &'static Palette,
    running: Option<(usize, char)>,
    queued: Vec<Vec<Line<'static>>>,
}

impl TranscriptLayout<'_> {
    fn total(&mut self) -> usize {
        self.cache.sync(
            self.transcript,
            self.width,
            self.glyphs,
            self.palette,
            self.expanded,
            self.running,
        );
        self.cache.total_lines(&self.queued)
    }

    /// The lines the screen shows, from `start` for `height` rows.
    ///
    /// Only the visible window is built: everything above it is counted, not
    /// wrapped, which is what keeps a 100,000-row transcript inside one frame.
    fn window(&mut self, start: usize, height: usize) -> Vec<Line<'static>> {
        self.cache.sync(
            self.transcript,
            self.width,
            self.glyphs,
            self.palette,
            self.expanded,
            self.running,
        );
        self.cache.window(
            self.transcript.rows(),
            &self.queued,
            Paint {
                width: self.width,
                glyphs: self.glyphs,
                palette: self.palette,
                running: self.running,
            },
            start,
            height,
        )
    }
}

/// The fold notice before a run of tool rows.
fn notice_line(hidden: usize, width: usize, palette: &'static Palette) -> Line<'static> {
    Line::from(Span::styled(
        clip(
            &format!("  {hidden} earlier tool calls · ctrl+e shows all"),
            width,
        )
        .0,
        palette.muted_style(),
    ))
}

/// Cells a row's marker takes before its text.
fn marker_width(kind: RowKind, glyphs: Glyphs) -> usize {
    match kind {
        RowKind::User => niki_render::display_width(glyphs.user) + 1,
        RowKind::Assistant => niki_render::display_width(glyphs.assistant) + 1,
        // The activity glyph and the static glyph are both one cell.
        RowKind::ToolCall => 2,
        RowKind::ToolResult => niki_render::display_width(glyphs.ok) + 1,
        RowKind::Error => niki_render::display_width(glyphs.failed) + 1,
        RowKind::Notice => 2,
        RowKind::Diff | RowKind::Summary | RowKind::SummaryFailed => 0,
    }
}

/// The Markdown styles a palette paints answers with, in the transcript and
/// in the overlay alike.
pub(crate) fn markdown_theme(palette: &Palette, ascii: bool) -> niki_render::MarkdownTheme {
    use niki_render::MarkdownTheme;
    let rgb = |color: niki_tui_themes::Rgb| niki_render::Rgb::new(color.r, color.g, color.b);
    let colored = |color: niki_tui_themes::Rgb| SpanStyle {
        color: Some(rgb(color)),
        ..SpanStyle::PLAIN
    };
    let mut headings = MarkdownTheme::plain().headings;
    for heading in &mut headings {
        heading.color = Some(rgb(palette.accent));
    }
    let code = SpanStyle {
        code: true,
        ..colored(palette.muted)
    };
    MarkdownTheme {
        text: colored(palette.body),
        headings,
        code,
        code_keyword: SpanStyle {
            code: true,
            bold: true,
            ..colored(palette.accent)
        },
        code_string: SpanStyle {
            code: true,
            ..colored(palette.ok)
        },
        code_comment: SpanStyle {
            code: true,
            italic: true,
            ..colored(palette.muted)
        },
        code_number: SpanStyle {
            code: true,
            ..colored(palette.error)
        },
        code_span: code,
        strong: SpanStyle {
            bold: true,
            ..colored(palette.body)
        },
        emphasis: SpanStyle {
            italic: true,
            ..colored(palette.body)
        },
        link: SpanStyle {
            underline: true,
            link: true,
            ..colored(palette.accent)
        },
        quote: SpanStyle {
            quote: true,
            ..colored(palette.muted)
        },
        list_marker: SpanStyle {
            bold: true,
            ..colored(palette.accent)
        },
        rule: colored(palette.muted),
        bullet: "-",
        quote_gutter: if ascii { "| " } else { "│ " },
        rule_text: if ascii { "-" } else { "─" },
        table_border: colored(palette.border),
        table_header: SpanStyle {
            bold: true,
            ..colored(palette.body)
        },
        table_glyphs: if ascii {
            ["|", "-", "+"]
        } else {
            ["│", "─", "┼"]
        },
    }
}

/// Whether an answer has no Markdown at all, so plain wrapping draws it
/// exactly as the renderer would, at a fraction of the cost.
///
/// Count and paint both ask this, so a row always takes one path for both.
fn is_plain(text: &str) -> bool {
    if text.contains(['`', '*', '_', '[', '|', '#', '>', '~', '\\']) {
        return false;
    }
    text.lines().all(|line| {
        let line = line.trim_start();
        let digits = line.bytes().take_while(u8::is_ascii_digit).count();
        !(line.starts_with("- ")
            || line.starts_with("+ ")
            || line == "-"
            || line.starts_with("---")
            || (digits > 0 && line[digits..].starts_with('.')))
    }) && !text.contains("\n\n")
}

/// An answer's lines: its Markdown rendered at `width`, at least one line.
fn answer_lines(
    text: &str,
    width: usize,
    theme: &niki_render::MarkdownTheme,
) -> Vec<niki_render::RenderedLine> {
    niki_render::render_markdown(text, width, theme)
}

/// Count one row's wrapped lines without building them.
fn count_row(row: &Row, width: usize, glyphs: Glyphs) -> CountedRow {
    let lines = match row.kind {
        RowKind::Diff => 1 + row.rendered.as_ref().map_or(0, Vec::len),
        RowKind::Summary | RowKind::SummaryFailed => 1,
        RowKind::Assistant if row.title.is_none() && !is_plain(&row.text) => {
            // Glyph choice never changes a line's width, so the plain theme
            // counts exactly what the painted one draws.
            let inner = width
                .saturating_sub(marker_width(RowKind::Assistant, glyphs))
                .max(1);
            answer_lines(&row.text, inner, &niki_render::MarkdownTheme::plain())
                .len()
                .max(1)
        }
        kind => {
            let text = match &row.title {
                Some(title) => format!("{title} {}", row.text),
                None => row.text.clone(),
            };
            let inner = width.saturating_sub(marker_width(kind, glyphs)).max(1);
            niki_render::wrap_rows(&text, inner)
        }
    };
    CountedRow {
        fingerprint: Fingerprint::of(row),
        lines: u32::try_from(lines).unwrap_or(u32::MAX),
    }
}
/// Wrap one row exactly as the screen paints it.
fn render_row(
    row: &Row,
    width: usize,
    glyphs: Glyphs,
    palette: &'static Palette,
    activity: Option<char>,
) -> Vec<Line<'static>> {
    if row.kind == RowKind::Diff {
        let mut lines = Vec::with_capacity(1 + row.rendered.as_ref().map_or(0, Vec::len));
        let title = row.title.clone().unwrap_or_default();
        lines.push(Line::from(Span::styled(
            clip(&title, width).0,
            palette.accent_style(),
        )));
        for line in row.rendered.iter().flatten() {
            lines.push(rendered_line(line, width));
        }
        return lines;
    }
    // The closing line of a turn is one row, always: it is a report, not
    // prose, so a narrow screen elides it instead of spilling it over two.
    if matches!(row.kind, RowKind::Summary | RowKind::SummaryFailed) {
        let style = if row.kind == RowKind::SummaryFailed {
            palette.error_style()
        } else {
            palette.muted_style()
        };
        return vec![Line::from(Span::styled(clip(&row.text, width).0, style))];
    }
    if row.kind == RowKind::Assistant && row.title.is_none() && !is_plain(&row.text) {
        let marker = format!("{} ", glyphs.assistant);
        let indent = " ".repeat(niki_render::display_width(&marker));
        let inner = width
            .saturating_sub(niki_render::display_width(&marker))
            .max(1);
        let theme = markdown_theme(palette, glyphs == niki_render::ASCII_GLYPHS);
        let rendered = answer_lines(&row.text, inner, &theme);
        if rendered.is_empty() {
            return vec![Line::from(Span::styled(marker, palette.muted_style()))];
        }
        return rendered
            .iter()
            .enumerate()
            .map(|(index, line)| {
                let lead = if index == 0 {
                    marker.clone()
                } else {
                    indent.clone()
                };
                let mut spans = vec![Span::styled(lead, palette.muted_style())];
                spans.extend(rendered_line(line, inner).spans);
                Line::from(spans)
            })
            .collect();
    }
    let (marker, style) = match row.kind {
        RowKind::User => (format!("{} ", glyphs.user), palette.accent_style()),
        RowKind::Assistant => (format!("{} ", glyphs.assistant), palette.body_style()),
        RowKind::ToolCall => {
            // A call that is still running carries the activity marker, so a
            // long step reads as alive rather than frozen.
            let glyph = activity.map_or_else(|| glyphs.tool.to_owned(), |glyph| glyph.to_string());
            (format!("{glyph} "), palette.muted_style())
        }
        RowKind::ToolResult => (format!("{} ", glyphs.ok), palette.ok_style()),
        RowKind::Error => (format!("{} ", glyphs.failed), palette.error_style()),
        RowKind::Notice => ("- ".to_owned(), palette.muted_style()),
        RowKind::Summary | RowKind::SummaryFailed | RowKind::Diff => unreachable!(),
    };
    let indent = " ".repeat(niki_render::display_width(&marker));
    let wrap_width = width
        .saturating_sub(niki_render::display_width(&marker))
        .max(1);
    let text = match &row.title {
        Some(title) => format!("{title} {}", row.text),
        None => row.text.clone(),
    };
    let wrapped = niki_render::wrap(&text, wrap_width);
    let mut lines = Vec::with_capacity(wrapped.len());
    for (index, chunk) in wrapped.into_iter().enumerate() {
        let lead = if index == 0 {
            marker.clone()
        } else {
            indent.clone()
        };
        lines.push(Line::from(vec![
            Span::styled(lead, palette.muted_style()),
            Span::styled(chunk, style),
        ]));
    }
    lines
}

/// The `queued: ` rows under the transcript.
fn queued_lines(prompt: &str, width: usize, palette: &'static Palette) -> Vec<Line<'static>> {
    let marker = "queued: ";
    let indent = " ".repeat(marker.len());
    let wrap_width = width.saturating_sub(marker.len()).max(1);
    niki_render::wrap(prompt, wrap_width)
        .into_iter()
        .enumerate()
        .map(|(index, chunk)| {
            let lead = if index == 0 {
                marker.to_owned()
            } else {
                indent.clone()
            };
            Line::from(vec![
                Span::styled(lead, palette.muted_style()),
                Span::styled(chunk, palette.muted_style()),
            ])
        })
        .collect()
}

/// Whether a row belongs to a run of tool work.
fn is_tool_row(kind: RowKind) -> bool {
    matches!(kind, RowKind::ToolCall | RowKind::ToolResult)
}

/// Tool rows a collapsed run keeps on screen, newest last.
///
/// A turn that runs a dozen commands would otherwise bury its own answer. The
/// newest rows stay visible and the rest are one `Ctrl+T` away.
pub(crate) const TOOL_ROWS_SHOWN: usize = 3;

/// One pre-rendered line, clipped to the viewport rather than wrapped.
pub(crate) fn rendered_line(line: &RenderedLine, width: usize) -> Line<'static> {
    let mut spans = Vec::new();
    let mut used = 0;
    for span in &line.spans {
        if used >= width {
            break;
        }
        let (text, cells) = clip(&span.text, width - used);
        if !text.is_empty() {
            spans.push(Span::styled(text, span_style(span.style)));
        }
        used += cells;
    }
    Line::from(spans)
}

fn span_style(style: SpanStyle) -> Style {
    let mut paint = Style::new();
    if let Some(color) = style.color {
        paint = paint.fg(Color::Rgb(color.r, color.g, color.b));
    }
    if style.bold {
        paint = paint.add_modifier(Modifier::BOLD);
    }
    if style.italic {
        paint = paint.add_modifier(Modifier::ITALIC);
    }
    if style.underline {
        paint = paint.add_modifier(Modifier::UNDERLINED);
    }
    paint
}

/// The longest prefix of `text` that fits in `width` cells, and its width.
fn clip(text: &str, width: usize) -> (String, usize) {
    let total = niki_render::display_width(text);
    if total <= width {
        return (text.to_owned(), total);
    }
    let mut clipped = String::new();
    let mut used = 0;
    for character in text.chars() {
        let cells = niki_render::display_width(&character.to_string());
        if used + cells > width {
            break;
        }
        clipped.push(character);
        used += cells;
    }
    (clipped, used)
}

/// The composer: one hairline rule, then the draft with a `›` where input
/// begins.
///
/// A frame would spend four rows and a border colour on one line of text. The
/// rule marks the input region with less ink, and the glyph survives the ASCII
/// mode as `>`.
fn draw_composer(frame: &mut Frame, app: &mut App, area: Rect) -> Option<Position> {
    if area.is_empty() {
        return None;
    }
    let palette = app.palette;
    let rule = app.glyphs.border().horizontal_top;
    let rule_row = Rect { height: 1, ..area };
    let rule_line = Line::from(Span::styled(
        rule.repeat(usize::from(area.width)),
        palette.border_style(),
    ));
    frame.render_widget(Paragraph::new(rule_line), rule_row);
    if area.height < 2 {
        return None;
    }
    let inner = Rect {
        y: area.y + 1,
        height: area.height - 1,
        ..area
    };

    let mark = app.marks().user;
    let prefix = niki_render::display_width(mark) + 1;
    let indent = " ".repeat(prefix);
    let rows = usize::from(inner.height);
    let (visible, offset) = app.composer.window(rows);
    let mut lines: Vec<Line<'static>> = if app.composer.is_empty() {
        vec![Line::from(vec![
            Span::styled(format!("{mark} "), palette.accent_style()),
            Span::styled(PLACEHOLDER, palette.muted_style()),
        ])]
    } else {
        visible
            .into_iter()
            .enumerate()
            .map(|(index, text)| {
                let lead = if index == 0 {
                    format!("{mark} ")
                } else {
                    indent.clone()
                };
                Line::from(vec![
                    Span::styled(lead, palette.accent_style()),
                    Span::styled(text.to_owned(), palette.body_style()),
                ])
            })
            .collect()
    };
    if app.composer.line_count() == 1
        && let Some(suffix) = app.inline_suggestion()
        && let Some(line) = lines.first_mut()
    {
        line.spans.push(Span::styled(suffix, palette.muted_style()));
    }
    frame.render_widget(Paragraph::new(lines), inner);

    let (row, column) = app.composer.row_col();
    let last_row = inner.height.saturating_sub(1);
    let last_column = inner.width.saturating_sub(1);
    let x = inner
        .x
        .saturating_add(u16::try_from(prefix).unwrap_or(last_column))
        .saturating_add(u16::try_from(column).unwrap_or(last_column))
        .min(inner.x.saturating_add(last_column));
    let y = inner
        .y
        .saturating_add(u16::try_from(row.saturating_sub(offset)).unwrap_or(last_row))
        .min(inner.y.saturating_add(last_row));
    Some(Position::new(x, y))
}

fn draw_completion(frame: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    let palette = app.palette;
    let marks = app.marks();
    let Some(completion) = app.completion() else {
        let Some(arguments) = app.arguments() else {
            return;
        };
        let mut lines = Vec::with_capacity(arguments.choices().len() + 1);
        for (index, choice) in arguments.choices().iter().enumerate() {
            let chosen = index == arguments.selected_index();
            let lead = if chosen {
                format!("{} ", marks.user)
            } else {
                "  ".to_owned()
            };
            let style = if chosen {
                palette.accent_style()
            } else {
                palette.muted_style()
            };
            lines.push(Line::from(vec![
                Span::styled(lead, style),
                Span::styled(format!("{} ", arguments.command()), palette.muted_style()),
                Span::styled(choice.value.clone(), style),
            ]));
        }
        let note = &arguments.selected().note;
        lines.push(Line::from(Span::styled(
            if note.is_empty() {
                "  tab completes · enter sends what you typed".to_owned()
            } else {
                format!("  {note}")
            },
            palette.muted_style(),
        )));
        frame.render_widget(Paragraph::new(lines), area);
        return;
    };
    let mut lines = Vec::with_capacity(completion.commands().len() + 1);
    for (index, command) in completion.commands().iter().enumerate() {
        let chosen = index == completion.selected_index();
        let lead = if chosen {
            format!("{} ", marks.user)
        } else {
            "  ".to_owned()
        };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.muted_style()
        };
        lines.push(Line::from(vec![
            Span::styled(lead, style),
            Span::styled(command.name, style),
        ]));
    }
    lines.push(Line::from(Span::styled(
        format!("  {}", completion.selected().summary),
        palette.muted_style(),
    )));
    frame.render_widget(Paragraph::new(lines), area);
}

/// The footer: the state line, then keys on the left and counts on the right.
///
/// The hint row never goes away. A person who has run a hundred turns still
/// forgets a chord, and the row costs nothing once the counts are right-aligned
/// beside it. The two groups degrade independently: the hints drop whole
/// entries until they fit, and if even one entry will not share the row the
/// counts get it alone. Both rows share the panel colour so the footer reads as
/// one band.
fn draw_footer(frame: &mut Frame, app: &App, area: Rect) {
    if area.is_empty() {
        return;
    }
    frame.render_widget(Block::default().style(app.palette.panel_style()), area);
    let rows = Layout::vertical([Constraint::Length(1), Constraint::Length(1)]).split(area);

    // A `[status_line]` program owns the footer rows it prints: one line
    // replaces the state line, two replace the hints as well. An empty answer
    // leaves the built-in footer, so a broken script costs nothing.
    let script = app.status_script_lines();
    let width = usize::from(area.width);
    let state = script
        .first()
        .map_or_else(|| app.status_line(), |line| ellipsize(line, width));
    let state = Line::from(Span::styled(state, app.palette.panel_style()));
    frame.render_widget(Paragraph::new(state), rows[0]);

    if let Some(line) = script.get(1) {
        let width = usize::from(rows[1].width);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                ellipsize(line, width),
                app.palette.muted_style(),
            ))),
            rows[1],
        );
        return;
    }

    let width = usize::from(rows[1].width);
    let accounting = app.accounting_line().unwrap_or_default();
    let accounting_width = niki_render::display_width(&accounting);
    // One blank column between the groups, and at least a dozen for keys: below
    // that the counts are the more useful half and take the row alone.
    let room = width.saturating_sub(accounting_width + 1);
    let hints = if accounting.is_empty() {
        app.hints(width)
    } else if room >= 12 {
        app.hints(room)
    } else {
        String::new()
    };

    let mut spans = Vec::new();
    if !hints.is_empty() {
        spans.push(Span::styled(hints.clone(), app.palette.muted_style()));
    }
    if !accounting.is_empty() {
        let pad = width.saturating_sub(
            niki_render::display_width(&hints) + niki_render::display_width(&accounting),
        );
        if pad > 0 {
            spans.push(Span::raw(" ".repeat(pad)));
        }
        spans.push(Span::styled(accounting, app.palette.muted_style()));
    }
    if !spans.is_empty() {
        frame.render_widget(Paragraph::new(Line::from(spans)), rows[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::display_dir_in;
    use super::{TranscriptCache, TranscriptLayout, VISIBLE_ROWS};
    use crate::app::{App, SessionInfo};
    use std::path::PathBuf;

    fn perf_app(history: usize) -> App {
        let mut app = App::new(SessionInfo {
            model: "mock:mock-model".to_owned(),
            mode: niki_policy::Mode::Manual,
            cwd: PathBuf::from("/fixture"),
        });
        for index in 0..history {
            if index % 2 == 0 {
                app.transcript.push_user(format!(
                    "history row {index}: the quick brown fox jumps over the lazy dog"
                ));
            } else {
                app.transcript.push_assistant(&format!(
                    "history row {index}: the quick brown fox jumps over the lazy dog"
                ));
                app.transcript.end_stream();
            }
        }
        app
    }

    #[test]
    fn an_answer_is_counted_exactly_as_it_is_painted() {
        let answers = [
            "plain words that wrap across the narrow width of a small screen",
            "# Title\n\n- one\n- two **bold**\n\n```rust\nfn main() { let x = 1; }\n```\n",
            "| File | Lines |\n|---|---:|\n| src/lib.rs | 120 |\n| src/main.rs | 4 |\n\ndone",
            "> quoted line\n\n1. first\n2. second with `code`",
        ];
        for text in answers {
            for width in [12usize, 30, 80] {
                for glyphs in [niki_render::UNICODE_GLYPHS, niki_render::ASCII_GLYPHS] {
                    let row = crate::transcript::Row {
                        kind: crate::transcript::RowKind::Assistant,
                        title: None,
                        text: text.to_owned(),
                        rendered: None,
                    };
                    let counted = super::count_row(&row, width, glyphs).lines as usize;
                    let painted =
                        super::render_row(&row, width, glyphs, &niki_tui_themes::NIKI, None).len();
                    assert_eq!(counted, painted, "width {width}: {text:?}");
                }
            }
        }
    }

    #[test]
    fn plain_answers_skip_the_markdown_renderer() {
        assert!(super::is_plain("just words, and a number 42."));
        for marked in [
            "a `code` span",
            "**bold**",
            "# heading",
            "- item",
            "1. item",
            "a | b",
            "two\n\nparagraphs",
            "---",
        ] {
            assert!(!super::is_plain(marked), "{marked:?}");
        }
    }

    #[test]
    fn a_table_answer_reaches_the_screen_aligned() {
        let mut app = perf_app(0);
        app.transcript
            .push_assistant("| a | bb |\n|---|---|\n| 1 | 2 |");
        app.transcript.end_stream();
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(60, 12)).expect("terminal");
        terminal
            .draw(|frame| super::draw(frame, &mut app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        let rows: Vec<String> = (0..12)
            .map(|y| {
                (0..60)
                    .map(|x| buffer[(x, y)].symbol().to_owned())
                    .collect::<String>()
            })
            .collect();
        let screen = rows.join("\n");
        assert!(screen.contains("│ a │ bb │"), "{screen}");
        assert!(screen.contains("│───┼────│"), "{screen}");
        assert!(screen.contains("│ 1 │ 2  │"), "{screen}");
    }

    #[test]
    fn a_256_colour_frame_holds_no_24_bit_colour() {
        use ratatui::style::Color;
        let mut app = perf_app(4);
        app.color_depth = niki_tui_themes::ColorDepth::Ansi256;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).expect("terminal");
        terminal
            .draw(|frame| super::draw(frame, &mut app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        assert!(
            buffer.content.iter().all(
                |cell| !matches!(cell.fg, Color::Rgb(..)) && !matches!(cell.bg, Color::Rgb(..))
            ),
            "every colour was mapped"
        );
        assert!(
            buffer
                .content
                .iter()
                .any(|cell| matches!(cell.fg, Color::Indexed(_))),
            "the palette still shows"
        );
    }

    #[test]
    fn a_no_colour_frame_resets_every_colour() {
        use ratatui::style::Color;
        let mut app = perf_app(4);
        app.color_depth = niki_tui_themes::ColorDepth::None;
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 20)).expect("terminal");
        terminal
            .draw(|frame| super::draw(frame, &mut app))
            .expect("draw");
        let buffer = terminal.backend().buffer();
        assert!(
            buffer
                .content
                .iter()
                .all(|cell| cell.fg == Color::Reset && cell.bg == Color::Reset)
        );
        let text: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("history row 0"), "the text is still drawn");
    }

    /// P13 measurement, not a gate: run with
    /// `cargo test --release -p niki-tui-live p13_render -- --ignored --nocapture`.
    #[test]
    #[ignore = "P13 measurement harness"]
    fn p13_render_preparation_at_replay_sizes() {
        for history in [1_000usize, 10_000, 100_000] {
            let mut app = perf_app(history);
            let mut cache = TranscriptCache::default();
            let palette = app.palette;
            let marks = app.marks();
            let expanded = app.tools_expanded();
            let mut cold = None;
            let mut samples = Vec::new();
            for frame in 0..31 {
                let queued = Vec::new();
                let start_at = std::time::Instant::now();
                let mut layout = TranscriptLayout {
                    transcript: &app.transcript,
                    cache: &mut cache,
                    width: 120,
                    expanded,
                    glyphs: marks,
                    palette,
                    running: None,
                    queued,
                };
                let total = layout.total();
                app.scroll.clamp(total, 35);
                if frame % 2 == 0 {
                    app.scroll.up(35);
                } else {
                    app.scroll.down(35);
                }
                let start = app.scroll.start(total, 35);
                let _ = layout.window(start, 35);
                let elapsed = start_at.elapsed().as_secs_f64() * 1000.0;
                if frame == 0 {
                    cold = Some(elapsed);
                } else {
                    samples.push(elapsed);
                }
            }
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let p95 = samples[(samples.len() as f64 * 0.95).ceil() as usize - 1];
            eprintln!(
                "P13 history={history} cold_ms={:.3} steady_p95_ms={:.3} median_ms={:.3}",
                cold.unwrap_or(0.0),
                p95,
                samples[samples.len() / 2]
            );
        }
    }

    #[test]
    fn the_layout_cache_stays_bounded_and_recounts_on_resize() {
        let mut app = perf_app(2_000);
        let mut cache = TranscriptCache::default();
        let palette = app.palette;
        let marks = app.marks();
        let expanded = app.tools_expanded();
        let total80 = {
            let mut layout = TranscriptLayout {
                transcript: &app.transcript,
                cache: &mut cache,
                width: 80,
                expanded,
                glyphs: marks,
                palette,
                running: None,
                queued: Vec::new(),
            };
            let total = layout.total();
            let mut start = 0;
            while start < total {
                let _ = layout.window(start, 35);
                start += 35;
            }
            assert!(
                layout.cache.visible.len() <= VISIBLE_ROWS,
                "{} rows held, cap {VISIBLE_ROWS}",
                layout.cache.visible.len()
            );
            total
        };
        // A narrower width wraps to at least as many lines; the count is
        // re-derived rather than reused from the old width.
        let total40 = {
            let mut layout = TranscriptLayout {
                transcript: &app.transcript,
                cache: &mut cache,
                width: 40,
                expanded,
                glyphs: marks,
                palette,
                running: None,
                queued: Vec::new(),
            };
            layout.total()
        };
        assert!(
            total40 > total80,
            "40 columns wrapped to {total40}, 80 to {total80}"
        );
        assert_eq!(cache.rows.len(), app.transcript.rows().len());
        app.transcript.push_assistant("one more row");
        app.transcript.end_stream();
        let total_after = {
            let mut layout = TranscriptLayout {
                transcript: &app.transcript,
                cache: &mut cache,
                width: 40,
                expanded,
                glyphs: marks,
                palette,
                running: None,
                queued: Vec::new(),
            };
            layout.total()
        };
        assert!(total_after > total40, "an appended row adds lines");
        assert!(cache.visible.len() <= VISIBLE_ROWS);
    }

    #[test]
    fn the_home_directory_collapses_to_a_tilde() {
        assert_eq!(
            display_dir_in("/home/dev/project", Some("/home/dev")),
            "~/project"
        );
        assert_eq!(display_dir_in("/home/dev", Some("/home/dev")), "~");
        assert_eq!(display_dir_in("/srv/app", Some("/home/dev")), "/srv/app");
        assert_eq!(display_dir_in("/srv/app", None), "/srv/app");
    }
}
