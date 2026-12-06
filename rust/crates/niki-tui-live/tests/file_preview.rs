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
