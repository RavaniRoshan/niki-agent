use niki_tui_themes::{GlyphMode, Palette};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};

use crate::approval::{ApprovalModal, ellipsize};
use crate::help::HelpOverlay;
use crate::model::ModelPicker;
use crate::palette::PaletteModal;
use crate::question::{QuestionModal, QuestionRow};
use crate::receipt::ReceiptModal;
use crate::settings::{Category, SettingsModal};
use crate::status::StatusCard;
use crate::threads::ThreadPicker;
use crate::trust::TrustModal;

/// Widest the overlay grows, so a line of help stays readable on a wide screen.
const MAX_WIDTH: u16 = 76;

/// Width the key map may use: three columns of chords stop fitting at the
/// width a prose panel wants, and the map is the one surface with no prose.
const HELP_WIDTH: u16 = 104;

/// The way out, printed in the key map's last row.
const HELP_FOOTER: &str = "? or escape closes; page up and page down scroll";

/// The same hint without the scroll reminder, for a terminal too narrow for it.
const HELP_FOOTER_SHORT: &str = "? or escape closes";

/// Column the status card's labels reserve, matching the help overlay's chords.
const LABEL_WIDTH: usize = 12;

pub(crate) fn approval(
    frame: &mut Frame,
    area: Rect,
    modal: &ApprovalModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    for (index, detail) in modal.body(width).into_iter().enumerate() {
        let style = if index == 0 {
            palette.accent_style()
        } else {
            palette.muted_style()
        };
        lines.push(Line::from(Span::styled(detail, style)));
    }
    if let Some(boundary) = modal.boundary() {
        lines.push(Line::from(Span::styled(
            ellipsize(boundary, width),
            palette.muted_style(),
        )));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        ellipsize(
            &format!(
                "the policy in {} mode needs your answer before it runs",
                modal.request().mode.label()
            ),
            width,
        ),
        palette.muted_style(),
    )));
    lines.push(Line::default());
    for (index, (_, label)) in modal.options().into_iter().enumerate() {
        let chosen = index == modal.selected();
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let marker = if chosen { "> " } else { "  " };
        lines.push(Line::from(Span::styled(format!("{marker}{label}"), style)));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        ellipsize(
            "y/a allow once | s allow session | d/n/escape refuse",
            width,
        ),
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(
        frame,
        area,
        "Approve a command",
        lines,
        palette,
        glyphs,
        height,
    );
}

pub(crate) fn question(
    frame: &mut Frame,
    area: Rect,
    modal: &QuestionModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let rows = modal.rows(width);
    let question_lines: Vec<&str> = rows
        .iter()
        .filter_map(|row| match row {
            QuestionRow::Question(line) => Some(line.as_str()),
            _ => None,
        })
        .collect();
    let rest: Vec<&QuestionRow> = rows
        .iter()
        .filter(|row| !matches!(row, QuestionRow::Question(_)))
        .collect();

    let natural = u16::try_from(rows.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    let rect = centered(area, natural, MAX_WIDTH);
    if rect.is_empty() {
        return;
    }
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_set(glyphs.border())
        .border_style(palette.accent_style())
        .style(palette.panel_style())
        .title(Line::from(Span::styled("Question", palette.accent_style())));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.is_empty() {
        return;
    }

    // The choices keep the bottom rows; the question takes whatever is left and
    // scrolls there, so a long question never pushes the options out of reach.
    let visible = usize::from(inner.height);
    // Keep one row for the question when the frame has room for it, so a long
    // question can be read by scrolling instead of being pushed out entirely.
    let reserve = usize::from(visible > 2 && !question_lines.is_empty());
    let pinned = rest.len().min(visible.saturating_sub(reserve));
    let question_height = visible - pinned;
    let question_offset = modal.question_offset(width, question_height);
    let rest_offset = modal.interactive_offset(pinned);

    draw_question_lines(
        frame,
        inner,
        question_height,
        question_lines.iter().copied().skip(question_offset),
        palette,
    );
    draw_question_rest(
        frame,
        inner,
        question_height,
        pinned,
        rest.iter().copied().skip(rest_offset),
        modal,
        palette,
    );
}

fn draw_question_lines<'a>(
    frame: &mut Frame,
    inner: Rect,
    height: usize,
    lines: impl Iterator<Item = &'a str>,
    palette: &Palette,
) {
    if height == 0 {
        return;
    }
    let area = Rect {
        x: inner.x,
        y: inner.y,
        width: inner.width,
        height: u16::try_from(height).unwrap_or(u16::MAX),
    };
    let lines: Vec<Line> = lines
        .map(|line| Line::from(Span::styled(line.to_owned(), palette.accent_style())))
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

fn draw_question_rest<'a>(
    frame: &mut Frame,
    inner: Rect,
    question_height: usize,
    height: usize,
    rows: impl Iterator<Item = &'a QuestionRow>,
    modal: &QuestionModal,
    palette: &Palette,
) {
    if height == 0 {
        return;
    }
    let area = Rect {
        x: inner.x,
        y: inner
            .y
            .saturating_add(u16::try_from(question_height).unwrap_or(u16::MAX)),
        width: inner.width,
        height: u16::try_from(height).unwrap_or(u16::MAX),
    };
    let lines: Vec<Line> = rows
        .map(|row| match row {
            QuestionRow::Count(text) => {
                Line::from(Span::styled(text.clone(), palette.muted_style()))
            }
            QuestionRow::Option { index, text } => {
                let chosen = *index == modal.selected();
                let marker = if chosen { "> " } else { "  " };
                let style = if chosen {
                    palette.accent_style()
                } else {
                    palette.body_style()
                };
                Line::from(Span::styled(format!("{marker}{text}"), style))
            }
            QuestionRow::Freeform { text } => {
                let focused = modal.is_freeform_selected();
                let marker = if focused { "> " } else { "  " };
                let style = if focused {
                    palette.accent_style()
                } else {
                    palette.muted_style()
                };
                Line::from(Span::styled(format!("{marker}{text}"), style))
            }
            QuestionRow::Hint(text) => {
                Line::from(Span::styled(text.clone(), palette.muted_style()))
            }
            QuestionRow::Question(_) => Line::default(),
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}

pub(crate) fn models(
    frame: &mut Frame,
    area: Rect,
    modal: &ModelPicker,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let mut lines = Vec::new();
    if modal.is_empty() {
        lines.push(Line::from(Span::styled(
            "no models are configured; add a [providers.NAME] block and [models].default",
            palette.muted_style(),
        )));
    }
    for (index, choice) in modal.choices().iter().enumerate() {
        let chosen = index == modal.selected();
        let marker = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{marker}{}", choice.spec), style),
            Span::styled(format!("  {}", choice.provider), palette.muted_style()),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "enter choose | up and down move | escape cancel",
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(frame, area, "Model", lines, palette, glyphs, height);
}

pub(crate) fn connect(
    frame: &mut Frame,
    area: Rect,
    modal: &crate::connect::ConnectModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    use crate::connect::Stage;

    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    match modal.stage() {
        Stage::Choose => {
            for (index, entry) in modal.entries().iter().enumerate() {
                let chosen = index == modal.selected();
                let (lead, style) = if chosen {
                    ("> ", palette.accent_style())
                } else {
                    ("  ", palette.body_style())
                };
                let state = if entry.connected {
                    "connected"
                } else if entry.keyless {
                    "no key needed"
                } else {
                    ""
                };
                lines.push(Line::from(vec![
                    Span::styled(format!("{lead}{}", entry.label), style),
                    Span::styled(format!("  {state}"), palette.muted_style()),
                ]));
            }
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                "enter choose | up and down move | escape cancel".to_owned(),
                palette.muted_style(),
            )));
        }
        stage => {
            let entry = modal.highlighted();
            let (heading, prompt): (String, String) = match stage {
                Stage::BaseUrl => (
                    "Endpoint".to_owned(),
                    "the base URL, for example https://example.test/v1".to_owned(),
                ),
                Stage::Key => {
                    let hint = entry
                        .and_then(|entry| entry.key_var.as_deref())
                        .map(|var| format!("paste the key, or press enter to use {var}"))
                        .unwrap_or_else(|| "paste the key".to_owned());
                    ("API key".to_owned(), hint)
                }
                Stage::Model => (
                    "Model".to_owned(),
                    "the model id this provider exposes".to_owned(),
                ),
                Stage::Choose => unreachable!("handled above"),
            };
            if let Some(entry) = entry {
                lines.push(Line::from(Span::styled(
                    format!("{} ({})", entry.label, entry.base_url),
                    palette.body_style(),
                )));
                lines.push(Line::default());
            }
            lines.push(Line::from(Span::styled(heading, palette.muted_style())));
            let draft = modal.draft();
            let shown = if stage == Stage::Key && !draft.is_empty() {
                "*".repeat(draft.chars().count())
            } else {
                draft.to_owned()
            };
            let (text, style) = if shown.is_empty() {
                (
                    if stage == Stage::Model {
                        format!("  {}", modal.placeholder())
                    } else {
                        format!("  {prompt}")
                    },
                    palette.muted_style(),
                )
            } else {
                (format!("  {shown}"), palette.accent_style())
            };
            lines.push(Line::from(Span::styled(ellipsize(&text, width), style)));
            if let Some(error) = modal.error() {
                lines.push(Line::default());
                lines.push(Line::from(Span::styled(
                    ellipsize(error, width),
                    palette.error_style(),
                )));
            }
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                "enter continue | escape back".to_owned(),
                palette.muted_style(),
            )));
        }
    }
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(
        frame,
        area,
        "Connect a provider",
        lines,
        palette,
        glyphs,
        height,
    );
}

pub(crate) fn threads(
    frame: &mut Frame,
    area: Rect,
    modal: &ThreadPicker,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let mut lines = Vec::new();
    if !modal.filter().is_empty() {
        lines.push(Line::from(Span::styled(
            format!("filter: {}", modal.filter()),
            palette.accent_style(),
        )));
    }
    if modal.is_empty() {
        lines.push(Line::from(Span::styled(
            "no sessions are saved yet",
            palette.muted_style(),
        )));
    } else if modal.is_filtered_empty() {
        lines.push(Line::from(Span::styled(
            "no session matches that filter",
            palette.muted_style(),
        )));
    }
    for index in modal.window() {
        let Some(entry) = modal.row(index) else {
            continue;
        };
        let chosen = index == modal.selected();
        let lead = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{lead}{}", entry.preview), style),
            Span::styled(
                format!("  {}  {}", entry.message_label(), entry.cwd),
                palette.muted_style(),
            ),
        ]));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        "enter open | type to filter | up and down move | escape cancel",
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(frame, area, "Sessions", lines, palette, glyphs, height);
}

pub(crate) fn drafts(
    frame: &mut Frame,
    area: Rect,
    modal: &crate::DraftPicker,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let mut lines = Vec::new();
    if let Some(name) = modal.editing() {
        lines.push(Line::from(Span::styled(
            format!("rename: {name}"),
            palette.accent_style(),
        )));
    } else if !modal.filter().is_empty() {
        lines.push(Line::from(Span::styled(
            format!("filter: {}", modal.filter()),
            palette.accent_style(),
        )));
    }
    if modal.is_empty() {
        lines.push(Line::from(Span::styled(
            "no drafts are parked yet; /park saves the composer",
            palette.muted_style(),
        )));
    } else if modal.is_filtered_empty() {
        lines.push(Line::from(Span::styled(
            "no draft matches that filter",
            palette.muted_style(),
        )));
    }
    for index in modal.window() {
        let Some(entry) = modal.row(index) else {
            continue;
        };
        let chosen = index == modal.selected();
        let lead = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let images = entry.image_label();
        let detail = if images.is_empty() {
            String::new()
        } else {
            format!("  {images}")
        };
        lines.push(Line::from(vec![
            Span::styled(format!("{lead}{}", entry.name), style),
            Span::styled(
                format!("  {}{detail}", entry.preview),
                palette.muted_style(),
            ),
        ]));
    }
    lines.push(Line::default());
    let footer = if modal.editing().is_some() {
        "enter saves the name | escape cancels"
    } else {
        "enter recall | type to filter | ctrl+r renames | delete removes | up and down move | escape cancel"
    };
    lines.push(Line::from(Span::styled(footer, palette.muted_style())));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(frame, area, "Drafts", lines, palette, glyphs, height);
}

pub(crate) fn help(
    frame: &mut Frame,
    area: Rect,
    modal: &HelpOverlay,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(HELP_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = vec![Line::default()];
    for (chord, text) in modal.rows() {
        lines.push(binding_line(chord, text, width, palette, glyphs));
    }
    let composer: Vec<(&str, &str)> = HelpOverlay::composer_entries()
        .iter()
        .copied()
        .filter(|(chord, _)| !modal.rows().iter().any(|(live, _)| live == chord))
        .collect();
    if !composer.is_empty() {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled("Composer", palette.accent_style())));
        for (chord, text) in composer {
            lines.push(binding_line(chord, text, width, palette, glyphs));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled("Commands", palette.accent_style())));
    for (name, summary) in HelpOverlay::command_entries() {
        lines.push(Line::from(vec![
            Span::styled(format!("{name:<12}"), palette.accent_style()),
            Span::styled(summary, palette.body_style()),
        ]));
    }
    let lines: Vec<Line> = lines.into_iter().skip(modal.offset()).collect();
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 3;
    let footer = if width >= niki_render::display_width(HELP_FOOTER) {
        HELP_FOOTER
    } else {
        HELP_FOOTER_SHORT
    };
    let footer = ellipsize(footer, width);
    render_with_footer(
        frame, area, "Keys", lines, palette, glyphs, height, HELP_WIDTH, &footer,
    );
}

/// One `chord  description` row, the chord column padded to a fixed width.
fn binding_line(
    chord: &str,
    text: &str,
    width: usize,
    palette: &Palette,
    glyphs: GlyphMode,
) -> Line<'static> {
    const CHORD_COLUMN: usize = 18;
    let chord_width = niki_render::display_width(chord);
    let padding = chord_width.max(CHORD_COLUMN) - chord_width;
    let room = width.saturating_sub(chord_width + padding);
    let clipped = ellipsize(text, room);
    let clipped = if glyphs == GlyphMode::Ascii {
        clipped.replace('\u{2026}', "...")
    } else {
        clipped
    };
    Line::from(vec![
        Span::styled(chord.to_owned(), palette.accent_style()),
        Span::raw(" ".repeat(padding)),
        Span::styled(clipped, palette.body_style()),
    ])
}

const SETTINGS_MAX_WIDTH: u16 = 96;
const SETTINGS_RAIL: usize = 14;

pub(crate) fn settings(
    frame: &mut Frame,
    area: Rect,
    modal: &SettingsModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(SETTINGS_MAX_WIDTH).saturating_sub(2));
    let wide = width >= 64;
    let body = width.saturating_sub(if wide { SETTINGS_RAIL } else { 0 });
    let max_rows = usize::from(area.height.saturating_sub(6)).max(3);
    let mut lines = Vec::new();
    if !modal.query().is_empty() {
        lines.push(Line::from(vec![
            Span::styled("search  ", palette.muted_style()),
            Span::styled(modal.query().to_owned(), palette.accent_style()),
        ]));
    }
    if let Some(error) = modal.key_error() {
        lines.push(Line::from(Span::styled(
            ellipsize(&format!("keys: {error}"), body),
            palette.error_style(),
        )));
    }
    if modal.category() == Category::Keys {
        push_key_rows(&mut lines, modal, palette, body, max_rows);
    } else {
        push_setting_rows(&mut lines, modal, palette, body, max_rows);
    }
    if let Some((text, error)) = modal.status() {
        let style = if error {
            palette.error_style()
        } else {
            palette.accent_style()
        };
        lines.push(Line::from(Span::styled(ellipsize(text, body), style)));
    }
    let footer = if modal.category() == Category::Keys {
        "tab category | type to search | esc back"
    } else {
        "tab category | type to search | enter previews | ctrl+s saves | ctrl+z or esc undoes"
    };
    lines.push(Line::from(Span::styled(
        ellipsize(footer, body),
        palette.muted_style(),
    )));
    let lines = if wide {
        with_rail(lines, modal.category(), palette)
    } else {
        with_category_header(lines, modal.category(), palette)
    };
    let height = u16::try_from(lines.len())
        .unwrap_or(u16::MAX)
        .saturating_add(2)
        .min(area.height);
    render_with(
        frame,
        area,
        "Settings",
        lines,
        palette,
        glyphs,
        height,
        SETTINGS_MAX_WIDTH,
    );
}

fn push_setting_rows(
    lines: &mut Vec<Line<'static>>,
    modal: &SettingsModal,
    palette: &Palette,
    width: usize,
    max_rows: usize,
) {
    let rows = modal.rows();
    let label_width = rows
        .iter()
        .map(|(label, _)| niki_render::display_width(label))
        .max()
        .unwrap_or(0);
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "no setting matches; backspace clears the search",
            palette.muted_style(),
        )));
        return;
    }
    for (index, (label, value)) in rows.iter().take(max_rows).enumerate() {
        let chosen = index == modal.selected();
        let lead = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let pad = " ".repeat(label_width.saturating_sub(niki_render::display_width(label)) + 2);
        let shipped = if modal.source(label) == "default" {
            "default".to_owned()
        } else {
            modal.source(label).to_owned()
        };
        let staged = if modal.is_changed(label) { " *" } else { "" };
        lines.push(Line::from(vec![
            Span::styled(format!("{lead}{label}{pad}"), style),
            Span::styled(value.clone(), palette.muted_style()),
            Span::styled(format!("  {shipped}{staged}"), palette.muted_style()),
        ]));
    }
    if let Some((label, _)) = rows.get(modal.selected()) {
        lines.push(Line::default());
        lines.push(Line::from(Span::styled(
            ellipsize(&format!("{label}: {}", modal.timing(label)), width),
            palette.muted_style(),
        )));
    }
}

fn push_key_rows(
    lines: &mut Vec<Line<'static>>,
    modal: &SettingsModal,
    palette: &Palette,
    width: usize,
    max_rows: usize,
) {
    let rows = modal.key_rows();
    if rows.is_empty() {
        lines.push(Line::from(Span::styled(
            "no binding matches; backspace clears the search",
            palette.muted_style(),
        )));
        return;
    }
    let label_width = rows
        .iter()
        .map(|(action, _)| niki_render::display_width(action))
        .max()
        .unwrap_or(0);
    let shown = rows.len().min(max_rows);
    for (index, (action, chord)) in rows.iter().take(shown).enumerate() {
        let chosen = index == modal.selected();
        let lead = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let pad = " ".repeat(label_width.saturating_sub(niki_render::display_width(action)) + 2);
        lines.push(Line::from(vec![
            Span::styled(format!("{lead}{action}{pad}"), style),
            Span::styled(chord.clone(), palette.muted_style()),
        ]));
    }
    if rows.len() > shown {
        lines.push(Line::from(Span::styled(
            ellipsize(
                &format!("… {} more; type to search", rows.len() - shown),
                width,
            ),
            palette.muted_style(),
        )));
    }
}

fn with_rail(lines: Vec<Line<'static>>, active: Category, palette: &Palette) -> Vec<Line<'static>> {
    lines
        .into_iter()
        .enumerate()
        .map(|(index, line)| {
            let cell = match Category::ALL.get(index) {
                Some(category) => {
                    let label = format!("{:<width$}", category.title(), width = SETTINGS_RAIL - 2);
                    let style = if *category == active {
                        palette.accent_style()
                    } else {
                        palette.muted_style()
                    };
                    Span::styled(label, style)
                }
                None => Span::styled(" ".repeat(SETTINGS_RAIL), palette.muted_style()),
            };
            let mut spans = vec![cell];
            spans.extend(line.spans);
            Line::from(spans)
        })
        .collect()
}

fn with_category_header(
    mut lines: Vec<Line<'static>>,
    active: Category,
    palette: &Palette,
) -> Vec<Line<'static>> {
    let mut spans = Vec::new();
    for (index, category) in Category::ALL.iter().enumerate() {
        if index > 0 {
            spans.push(Span::styled("  ", palette.muted_style()));
        }
        let label = if *category == active {
            format!("[{}]", category.title())
        } else {
            category.title().to_owned()
        };
        let style = if *category == active {
            palette.accent_style()
        } else {
            palette.muted_style()
        };
        spans.push(Span::styled(label, style));
    }
    let mut header = vec![Line::from(spans)];
    header.append(&mut lines);
    header
}

pub(crate) fn status(
    frame: &mut Frame,
    area: Rect,
    modal: &StatusCard,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let label_width = LABEL_WIDTH.min(width);
    let value_width = width.saturating_sub(label_width);
    let natural = u16::try_from(modal.fields().len())
        .unwrap_or(u16::MAX)
        .saturating_add(2);
    // A card that fits is always drawn from its first line; only a terminal
    // too short for every line honours the scroll offset.
    let offset = if natural > area.height {
        modal.offset()
    } else {
        0
    };
    let lines: Vec<Line> = modal
        .fields()
        .iter()
        .skip(offset)
        .map(|field| {
            let label = ellipsize(&field.label, label_width);
            Line::from(vec![
                Span::styled(format!("{label:<label_width$}"), palette.accent_style()),
                Span::styled(ellipsize(&field.value, value_width), palette.body_style()),
            ])
        })
        .collect();
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(frame, area, "Status", lines, palette, glyphs, height);
}

pub(crate) fn palette(
    frame: &mut Frame,
    area: Rect,
    modal: &PaletteModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    let query = modal.query();
    lines.push(Line::from(vec![
        Span::styled("> ", palette.accent_style()),
        if query.is_empty() {
            Span::styled("type to search", palette.muted_style())
        } else {
            Span::styled(query.to_owned(), palette.body_style())
        },
    ]));
    let window = modal.window();
    if window.is_empty() {
        lines.push(Line::from(Span::styled(
            "nothing matches that search",
            palette.muted_style(),
        )));
    }
    for (index, entry) in window {
        let chosen = index == modal.selected();
        let lead = if chosen { "> " } else { "  " };
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let mut spans = vec![Span::styled(format!("{lead}{}", entry.label), style)];
        if let Some(chord) = &entry.chord {
            spans.push(Span::styled(
                format!("  {chord}"),
                if chosen {
                    palette.accent_style()
                } else {
                    palette.muted_style()
                },
            ));
        }
        if let Some(reason) = &entry.disabled {
            spans.push(Span::styled(
                format!("  unavailable: {reason}"),
                palette.muted_style(),
            ));
        }
        lines.push(Line::from(spans));
    }
    if let Some(entry) = modal.selected_entry() {
        let detail = entry
            .disabled
            .as_ref()
            .map_or(entry.detail.as_str(), String::as_str);
        if !detail.is_empty() {
            lines.push(Line::default());
            lines.push(Line::from(Span::styled(
                ellipsize(detail, width),
                if entry.disabled.is_some() {
                    palette.muted_style()
                } else {
                    palette.body_style()
                },
            )));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        ellipsize(
            "enter run | type to search | up and down move | escape cancel",
            width,
        ),
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(frame, area, "Commands", lines, palette, glyphs, height);
}

/// What the draft will send: the facts, each attached item, and the selected
/// item's first lines. `d` removes the selected item and the sheet reopens on
/// what is left.
pub(crate) fn receipt(
    frame: &mut Frame,
    area: Rect,
    modal: &ReceiptModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    for fact in modal.facts() {
        lines.push(Line::from(Span::styled(
            ellipsize(fact, width),
            palette.muted_style(),
        )));
    }
    lines.push(Line::default());
    if modal.items().is_empty() {
        lines.push(Line::from(Span::styled(
            "nothing is attached; the typed words are the whole request",
            palette.body_style(),
        )));
    }
    for index in modal.window() {
        let item = &modal.items()[index];
        let chosen = index == modal.selected();
        let mut spans = vec![Span::styled(
            format!("{}{}", if chosen { "> " } else { "  " }, item.label),
            if chosen {
                palette.accent_style()
            } else {
                palette.body_style()
            },
        )];
        if !item.detail.is_empty() {
            spans.push(Span::styled(
                format!("  {}", item.detail),
                palette.muted_style(),
            ));
        }
        lines.push(Line::from(spans));
    }
    lines.push(Line::default());
    if let Some(item) = modal.selected_item() {
        if item.preview.is_empty() {
            lines.push(Line::from(Span::styled(
                "(no preview)",
                palette.muted_style(),
            )));
        }
        for line in modal.preview() {
            lines.push(Line::from(Span::styled(
                ellipsize(&line, width),
                palette.body_style(),
            )));
        }
        if item.preview.len() > crate::receipt::PREVIEW_ROWS {
            lines.push(Line::from(Span::styled(
                "page down reads the rest",
                palette.muted_style(),
            )));
        }
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        ellipsize(
            "d remove | up and down choose | page up and page down read | escape close",
            width,
        ),
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(
        frame,
        area,
        "Prompt receipt",
        lines,
        palette,
        glyphs,
        height,
    );
}

pub(crate) fn trust(
    frame: &mut Frame,
    area: Rect,
    modal: &TrustModal,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    let width = usize::from(area.width.min(MAX_WIDTH).saturating_sub(2));
    let mut lines: Vec<Line> = Vec::new();
    for (index, detail) in modal.body(width).into_iter().enumerate() {
        let style = if index == 0 {
            palette.accent_style()
        } else {
            palette.muted_style()
        };
        lines.push(Line::from(Span::styled(detail, style)));
    }
    lines.push(Line::default());
    for (index, label) in modal.options().into_iter().enumerate() {
        let chosen = index == modal.selected();
        let style = if chosen {
            palette.accent_style()
        } else {
            palette.body_style()
        };
        let marker = if chosen { "> " } else { "  " };
        lines.push(Line::from(Span::styled(format!("{marker}{label}"), style)));
    }
    lines.push(Line::default());
    lines.push(Line::from(Span::styled(
        ellipsize(
            "y trust | n/escape not now | enter takes the highlight",
            width,
        ),
        palette.muted_style(),
    )));
    let height = u16::try_from(lines.len()).unwrap_or(u16::MAX) + 2;
    render(
        frame,
        area,
        "Trust this workspace",
        lines,
        palette,
        glyphs,
        height,
    );
}

fn render(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    palette: &Palette,
    glyphs: GlyphMode,
    height: u16,
) {
    render_with(
        frame, area, title, lines, palette, glyphs, height, MAX_WIDTH,
    );
}

/// A box whose last inner row is a fixed hint, so the way out stays visible
/// when the body scrolls past the bottom of the terminal.
#[expect(
    clippy::too_many_arguments,
    reason = "the frame, the box and the paint are all already named at the call site"
)]
fn render_with_footer(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    palette: &Palette,
    glyphs: GlyphMode,
    height: u16,
    max_width: u16,
    footer: &str,
) {
    let rect = centered(area, height, max_width);
    if rect.is_empty() {
        return;
    }
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_set(glyphs.border())
        .border_style(palette.accent_style())
        .style(palette.panel_style())
        .title(Line::from(Span::styled(
            title.to_owned(),
            palette.accent_style(),
        )));
    let inner = block.inner(rect);
    frame.render_widget(block, rect);
    if inner.height == 0 {
        return;
    }
    let body = Rect {
        height: inner.height.saturating_sub(1),
        ..inner
    };
    frame.render_widget(
        Paragraph::new(lines)
            .style(palette.panel_style())
            .wrap(Wrap { trim: false }),
        body,
    );
    let hint = Rect {
        y: inner.y + inner.height - 1,
        height: 1,
        ..inner
    };
    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            footer.to_owned(),
            palette.muted_style(),
        )))
        .style(palette.panel_style()),
        hint,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "the frame, the box and the paint are all already named at the call site"
)]
fn render_with(
    frame: &mut Frame,
    area: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    palette: &Palette,
    glyphs: GlyphMode,
    height: u16,
    max_width: u16,
) {
    render_in(
        frame,
        centered(area, height, max_width),
        title,
        lines,
        palette,
        glyphs,
    );
}

fn render_in(
    frame: &mut Frame,
    rect: Rect,
    title: &str,
    lines: Vec<Line<'static>>,
    palette: &Palette,
    glyphs: GlyphMode,
) {
    if rect.is_empty() {
        return;
    }
    frame.render_widget(Clear, rect);
    let block = Block::bordered()
        .border_set(glyphs.border())
        .border_style(palette.accent_style())
        .style(palette.panel_style())
        .title(Line::from(Span::styled(
            title.to_owned(),
            palette.accent_style(),
        )));
    let paragraph = Paragraph::new(lines)
        .style(palette.panel_style())
        .block(block)
        .wrap(Wrap { trim: false });
    frame.render_widget(paragraph, rect);
}

/// A box of `height` rows, as wide as `max_width` allows, centred in `area`.
fn centered(area: Rect, height: u16, max_width: u16) -> Rect {
    let width = area.width.min(max_width);
    let height = height.min(area.height);
    let vertical = Layout::vertical([Constraint::Length(height)])
        .flex(ratatui::layout::Flex::Center)
        .split(area)[0];
    Layout::horizontal([Constraint::Length(width)])
        .flex(ratatui::layout::Flex::Center)
        .split(vertical)[0]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::status::{StatusCard, StatusField};
    use niki_tui_themes::NIKI;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::buffer::Buffer;

    static PALETTE: Palette = NIKI;

    fn card() -> StatusCard {
        StatusCard::new(vec![
            StatusField::new("model", "mock:mock-model"),
            StatusField::new("provider", "mock"),
            StatusField::new("mode", "manual"),
            StatusField::new("session", "abc123 new"),
            StatusField::new("session file", "unknown"),
            StatusField::new("workspace", "/work"),
            StatusField::new("tokens", "not measured yet"),
            StatusField::new("skills", "2"),
            StatusField::new("client", "niki 2.1.1"),
        ])
    }

    fn render(card: &StatusCard, width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                status(frame, area, card, &PALETTE, GlyphMode::Unicode);
            })
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    fn row(buffer: &Buffer, y: u16) -> String {
        let mut text = String::new();
        for x in 0..buffer.area.width {
            text.push_str(buffer.cell((x, y)).map_or(" ", |cell| cell.symbol()));
        }
        text
    }

    fn text(buffer: &Buffer) -> String {
        (0..buffer.area.height)
            .map(|y| row(buffer, y))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_help(width: u16, height: u16) -> Buffer {
        let backend = TestBackend::new(width, height);
        let mut terminal = Terminal::new(backend).expect("terminal");
        terminal
            .draw(|frame| {
                let area = frame.area();
                help(
                    frame,
                    area,
                    &HelpOverlay::new(),
                    &PALETTE,
                    GlyphMode::Unicode,
                );
            })
            .expect("draw");
        terminal.backend().buffer().clone()
    }

    #[test]
    fn the_key_map_lists_each_chord_with_its_description() {
        for width in [120u16, 70, 40] {
            let buffer = render_help(width, 60);
            let screen = text(&buffer);
            assert!(screen.contains("Composer"), "at {width}: {screen}");
            assert!(screen.contains("Commands"), "at {width}: {screen}");
            assert!(screen.contains("ctrl+d"), "at {width}: {screen}");
            assert!(screen.contains("Leave the app"), "at {width}: {screen}");
        }
    }

    #[test]
    fn a_narrow_key_map_keeps_the_way_out_whole() {
        let buffer = render_help(40, 16);
        let screen = text(&buffer);
        assert!(screen.contains("? or escape closes"), "{screen}");
        assert!(
            !screen.contains("page d"),
            "the hint must not be cut mid-word:\n{screen}"
        );
    }

    #[test]
    fn the_way_out_stays_visible_when_the_body_overflows() {
        let buffer = render_help(120, 16);
        let screen = text(&buffer);
        assert!(
            screen.contains("? or escape closes"),
            "the hint must survive a short terminal:\n{screen}"
        );
    }

    #[test]
    fn every_labelled_line_is_drawn_with_its_value() {
        let buffer = render(&card(), 60, 14);
        let screen = text(&buffer);
        assert!(screen.contains("Status"), "{screen}");
        for field in card().fields() {
            assert!(
                screen.contains(&field.label),
                "{} missing from {screen}",
                field.label
            );
            assert!(
                screen.contains(&field.value),
                "{} missing from {screen}",
                field.value
            );
        }
    }

    #[test]
    fn a_narrow_terminal_clips_every_line_to_its_width() {
        let card = StatusCard::new(vec![
            StatusField::new("model", "provider:".to_owned() + &"m".repeat(80)),
            StatusField::new("workspace", "/a/very/long/workspace/path/that/keeps/going"),
        ]);
        let buffer = render(&card, 20, 10);
        let screen = text(&buffer);
        for line in screen.lines() {
            assert!(
                niki_render::display_width(line) <= 20,
                "line wider than the terminal: {line:?}"
            );
        }
        assert!(
            screen.contains('…'),
            "a clipped value is marked: {screen:?}"
        );
    }

    #[test]
    fn a_twenty_by_six_terminal_draws_without_panicking() {
        let buffer = render(&card(), 20, 6);
        assert_eq!(buffer.area.width, 20);
        assert_eq!(buffer.area.height, 6);
        assert!(text(&buffer).contains("Status"));
    }
}
