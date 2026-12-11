//! Clicking a path in the transcript, or `/open`, shows the file beside the
//! conversation. Checked against a `TestBackend` buffer.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use niki_agent::AgentEvent;
use niki_policy::Mode;
use niki_tui_live::{App, Pane, SessionInfo, draw};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

fn workspace() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("workspace");
    std::fs::create_dir(dir.path().join("src")).expect("src");
    let text: String = (1..=80).map(|n| format!("fn line_{n}() {{}}\n")).collect();
    std::fs::write(dir.path().join("src/lib.rs"), text).expect("file");
    dir
}

fn app(root: &std::path::Path) -> App {
    App::new(SessionInfo {
        model: "mock:mock-model".to_owned(),
        mode: Mode::Manual,
        cwd: root.to_path_buf(),
    })
}

fn render(app: &mut App, width: u16, height: u16) -> Buffer {
    let backend = TestBackend::new(width, height);
    let mut terminal = Terminal::new(backend).expect("terminal");
    terminal.draw(|frame| draw(frame, app)).expect("draw");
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
        .map(|y| row(buffer, y).trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The cell where `needle` starts on screen.
fn find(buffer: &Buffer, needle: &str) -> (u16, u16) {
    for y in 0..buffer.area.height {
        let line = row(buffer, y);
        if let Some(at) = line.find(needle) {
            let column = line[..at].chars().count();
            return (u16::try_from(column).expect("column"), y);
        }
    }
    panic!("{needle:?} is not on screen:\n{}", text(buffer));
}

fn type_text(app: &mut App, text: &str) {
    for character in text.chars() {
        let _ = app.handle_key(KeyEvent::new(KeyCode::Char(character), KeyModifiers::NONE));
    }
}

fn answered(app: &mut App, answer: &str) {
    type_text(app, "where is it?");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    app.apply(AgentEvent::Text(answer.to_owned()));
}

#[test]
fn clicking_a_path_with_a_line_opens_the_file_there_beside_the_chat() {
    let root = workspace();
    let mut app = app(root.path());
    answered(&mut app, "The parser starts at src/lib.rs:40 in the crate.");
    let buffer = render(&mut app, 150, 40);
    let (column, y) = find(&buffer, "lib.rs:40");

    assert!(app.click(column + 2, y), "the click lands on the path");
    assert!(app.workspace_open());
    assert_eq!(app.workspace().focus, Pane::Inspector);
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let buffer = render(&mut app, 150, 40);
    let screen = text(&buffer);
    assert!(screen.contains("File · src/lib.rs:40"), "{screen}");
    assert!(
        screen.contains("›40 fn line_40() {}"),
        "the line is marked:\n{screen}"
    );
    assert!(
        screen.contains("The parser starts at"),
        "the chat stays beside it"
    );
    let (gutter, _) = find(&buffer, "›40 fn line_40");
    assert!(gutter >= 70, "the file takes about half the body: {gutter}");
}

#[test]
fn a_click_on_a_word_or_a_missing_file_does_nothing() {
    let root = workspace();
    let mut app = app(root.path());
    answered(&mut app, "Nothing in src/missing.rs matters here.");
    let buffer = render(&mut app, 150, 40);
    let (column, y) = find(&buffer, "Nothing");
    assert!(!app.click(column, y));
    let (column, y) = find(&buffer, "missing.rs");
    assert!(!app.click(column, y), "a path that names no file");
    assert!(!app.workspace_open());
    assert!(!app.click(0, 39), "the footer is not the transcript");
}

#[test]
fn open_shows_a_file_from_the_keyboard_and_the_keys_scroll_it() {
    let root = workspace();
    let mut app = app(root.path());
    type_text(&mut app, "/open src/lib.rs:5");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.workspace_open());
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let screen = text(&render(&mut app, 120, 30));
    assert!(screen.contains("File · src/lib.rs:5"), "{screen}");
    assert!(screen.contains("› 5 fn line_5() {}"), "{screen}");

    for _ in 0..3 {
        let _ = app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));
    }
    let screen = text(&render(&mut app, 120, 30));
    assert!(
        !screen.contains("fn line_5() {}"),
        "scrolled past it:\n{screen}"
    );

    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert_eq!(app.workspace().focus, Pane::Conversation);
}

#[test]
fn the_wheel_over_the_file_scrolls_the_file() {
    let root = workspace();
    let mut app = app(root.path());
    app.open_file("src/lib.rs", None);
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let buffer = render(&mut app, 150, 30);
    let (column, y) = find(&buffer, " 1 fn line_1()");
    app.wheel_at(false, Some((column, y)));
    let screen = text(&render(&mut app, 150, 30));
    assert!(!screen.contains(" 1 fn line_1()"), "{screen}");
    assert!(screen.contains(" 4 fn line_4()"), "{screen}");
}

#[test]
fn a_file_that_cannot_be_shown_says_why() {
    let root = workspace();
    let mut app = app(root.path());
    type_text(&mut app, "/open ../outside.txt");
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let screen = text(&render(&mut app, 120, 30));
    assert!(
        screen.contains("no such file in the workspace")
            || screen.contains("outside the workspace"),
        "{screen}"
    );
}

#[test]
fn on_a_narrow_screen_the_file_takes_the_body_and_escape_goes_back() {
    let root = workspace();
    let mut app = app(root.path());
    answered(&mut app, "See src/lib.rs:12.");
    let buffer = render(&mut app, 80, 30);
    let (column, y) = find(&buffer, "src/lib.rs:12");
    assert!(app.click(column, y));
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let screen = text(&render(&mut app, 80, 30));
    assert!(screen.contains("12 fn line_12() {}"), "{screen}");
    assert!(
        !screen.contains("See src/lib.rs"),
        "one pane at a time:\n{screen}"
    );
    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    let screen = text(&render(&mut app, 80, 30));
    assert!(screen.contains("See src/lib.rs:12"), "{screen}");
}

#[test]
fn two_documents_live_in_tabs_and_clicking_switches_them() {
    let root = workspace();
    std::fs::write(
        root.path().join("src/other.rs"),
        "other_alpha\nother_beta\nother_gamma\n",
    )
    .expect("other file");
    let mut app = app(root.path());
    app.open_file("src/lib.rs", Some(3));
    app.open_file("src/other.rs", None);
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let buffer = render(&mut app, 220, 35);
    let screen = text(&buffer);
    assert!(
        screen.contains("Evidence"),
        "the strip lists the views:\n{screen}"
    );
    assert!(
        screen.contains("lib.rs ×"),
        "the first document keeps its tab:\n{screen}"
    );
    assert!(
        screen.contains("[other.rs ×]"),
        "the showing tab is bracketed:\n{screen}"
    );
    assert!(screen.contains("other_alpha"), "{screen}");

    let (column, y) = find(&buffer, "Evidence");
    assert!(app.click(column + 2, y), "the Evidence label is clickable");
    let screen = text(&render(&mut app, 220, 35));
    assert!(
        !screen.contains("other_alpha"),
        "the evidence view replaced the document:\n{screen}"
    );
    assert!(
        !screen.contains("File · src/other.rs"),
        "the evidence view replaced the document:\n{screen}"
    );

    let buffer = render(&mut app, 220, 35);
    let (column, y) = find(&buffer, "other.rs ×");
    assert!(app.click(column + 2, y), "the document label is clickable");
    let screen = text(&render(&mut app, 220, 35));
    assert!(screen.contains("File · src/other.rs"), "{screen}");
    assert!(screen.contains("other_alpha"), "{screen}");
}

#[test]
fn closing_a_document_tab_and_reopening_it_keeps_its_place() {
    let root = workspace();
    std::fs::write(
        root.path().join("src/other.rs"),
        "other_alpha\nother_beta\n",
    )
    .expect("other file");
    let mut app = app(root.path());
    app.open_file("src/lib.rs", None);
    app.open_file("src/other.rs", None);
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let buffer = render(&mut app, 170, 35);
    let (column, y) = find(&buffer, "other.rs ×");
    // The × is the label's last cell.
    assert!(
        app.click(column + "other.rs ".len() as u16, y),
        "the × closes"
    );
    let screen = text(&render(&mut app, 170, 35));
    assert!(
        !screen.contains("other.rs ×"),
        "the closed tab leaves the strip:\n{screen}"
    );
    assert!(
        screen.contains("fn line_1"),
        "the other document shows:\n{screen}"
    );

    assert!(app.reopen_inspector_tab());
    let screen = text(&render(&mut app, 170, 35));
    assert!(screen.contains("other_alpha"), "reopened:\n{screen}");
}

#[test]
fn the_rail_lists_indexed_files_and_the_filter_narrows_them() {
    let root = workspace();
    std::fs::create_dir(root.path().join(".git")).expect("root marker");
    std::fs::write(root.path().join("src/other.rs"), "other_alpha\n").expect("other file");
    let mut app = app(root.path());
    app.toggle_rail_files();
    assert!(app.workspace_open());
    let buffer = render(&mut app, 170, 35);
    let screen = text(&buffer);
    assert!(
        screen.contains("Files"),
        "the rail title switches:\n{screen}"
    );
    assert!(
        screen.contains("src/"),
        "the collapsed tree shows its directory:\n{screen}"
    );
    assert!(
        !screen.contains("lib.rs"),
        "collapsed directories hide their files:\n{screen}"
    );

    let (column, y) = find(&buffer, "src/");
    assert!(app.click(column, y), "clicking the directory expands it");
    let screen = text(&render(&mut app, 170, 35));
    assert!(screen.contains("lib.rs"), "expanded:\n{screen}");
    assert!(screen.contains("other.rs"), "expanded:\n{screen}");

    app.begin_rail_filter();
    assert!(app.rail_filtering());
    type_text(&mut app, "other");
    assert_eq!(app.workspace().rail_filter, "other");
    assert_eq!(
        app.composer.text(),
        "",
        "filter text never reaches the draft"
    );
    let screen = text(&render(&mut app, 170, 35));
    assert!(screen.contains("filter: other"), "{screen}");
    assert!(screen.contains("other.rs"), "{screen}");
    assert!(!screen.contains("lib.rs"), "filtered out:\n{screen}");

    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(!app.rail_filtering(), "enter finishes the filter");
    // A second Enter on the focused rail opens the selected file.
    let _ = app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let screen = text(&render(&mut app, 170, 35));
    assert!(screen.contains("File · src/other.rs"), "{screen}");
    assert!(screen.contains("other_alpha"), "{screen}");
}

#[test]
fn a_second_open_supersedes_the_first_load_for_the_same_path() {
    let root = workspace();
    let mut app = app(root.path());
    app.open_file("src/lib.rs", Some(3));
    app.open_file("src/lib.rs", Some(40));
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let view = app.workspace().file_view.as_ref().expect("document");
    assert_eq!(view.line, Some(40), "the newest request wins");
    assert!(!view.loading);
    let screen = text(&render(&mut app, 150, 35));
    assert!(
        screen.contains("›40 fn line_40() {}"),
        "the settled line is the second request's:\n{screen}"
    );
}

#[test]
fn a_document_refreshes_after_an_external_edit_and_searches_inside() {
    let root = workspace();
    let mut app = app(root.path());
    app.open_file("src/lib.rs", None);
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let screen = text(&render(&mut app, 150, 35));
    assert!(screen.contains("fn line_1"), "{screen}");

    // An editor (or the agent) rewrites the file under the open tab.
    let mut contents = std::fs::read_to_string(root.path().join("src/lib.rs")).expect("read back");
    contents.push_str("fn needle_marker() {}\n");
    std::fs::write(root.path().join("src/lib.rs"), contents).expect("external edit");

    assert!(app.refresh_active_file());
    assert!(app.wait_for_file(std::time::Duration::from_secs(5)));
    let last = app.transcript.rows().last().expect("notice");
    assert!(last.text.contains("reloaded"), "{}", last.text);
    let view = app.workspace().file_view.as_ref().expect("document");
    assert_eq!(view.lines.len(), 81);
    assert!(view.lines[80].contains("needle_marker"));

    app.begin_file_search();
    assert!(app.file_searching());
    type_text(&mut app, "needle_marker");
    let view = app.workspace().file_view.as_ref().expect("document");
    assert_eq!(view.search_matches, vec![80]);
    assert_eq!(
        app.composer.text(),
        "",
        "search text never reaches the draft"
    );

    let _ = app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
    assert!(!app.file_searching());
    let screen = text(&render(&mut app, 150, 35));
    assert!(
        screen.contains("needle_marker"),
        "the match stays marked:\n{screen}"
    );
}
