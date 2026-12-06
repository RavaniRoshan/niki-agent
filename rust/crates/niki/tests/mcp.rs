//! `niki mcp` end to end against a temporary `NIKI_HOME`.

use std::path::Path;
use std::process::{Command, Output};

fn run(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_niki"))
        .args(args)
        .env("NIKI_HOME", home)
        .env_remove("TOKEN")
        .output()
        .expect("run niki")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn config(home: &Path) -> String {
    std::fs::read_to_string(home.join("config.toml")).unwrap_or_default()
}

#[test]
fn an_http_server_is_added_listed_and_removed() {
    let home = tempfile::tempdir().expect("home");
    std::fs::write(
        home.path().join("config.toml"),
        "# hand-written\n[models]\ndefault = \"mock:m\"\n",
    )
    .expect("config");

    let added = run(
        home.path(),
        &[
            "mcp",
            "add",
            "docs",
            "--url",
            "https://mcp.example.test/mcp",
            "--header",
            "Authorization: Bearer ${TOKEN}",
        ],
    );
    assert_eq!(added.status.code(), Some(0), "{}", stderr(&added));
    assert!(stdout(&added).contains("added MCP server docs"));
    assert!(
        !stderr(&added).contains("plain text"),
        "a ${{VAR}} header is not a stored secret"
    );
    let text = config(home.path());
    assert!(text.starts_with("# hand-written\n[models]"), "{text}");
    assert!(text.contains("[mcp_servers.docs]"), "{text}");
    assert!(
        text.contains("Bearer ${TOKEN}"),
        "the reference stays unexpanded"
    );

    let again = run(
        home.path(),
        &["mcp", "add", "docs", "--url", "https://other.test/mcp"],
    );
    assert_eq!(again.status.code(), Some(2));
    assert!(stderr(&again).contains("--force"), "{}", stderr(&again));

    let listed = run(home.path(), &["mcp", "list", "--json"]);
    assert_eq!(listed.status.code(), Some(0), "listing needs no secret");
    let value: serde_json::Value = serde_json::from_slice(&listed.stdout).expect("JSON");
    assert_eq!(value[0]["target"], "https://mcp.example.test/mcp");
    assert!(
        !stdout(&listed).contains("Bearer"),
        "header values stay private"
    );

    let removed = run(home.path(), &["mcp", "remove", "docs"]);
    assert_eq!(removed.status.code(), Some(0), "{}", stderr(&removed));
    let text = config(home.path());
    assert!(!text.contains("mcp_servers"), "{text}");
    assert!(text.contains("# hand-written"), "{text}");

    let missing = run(home.path(), &["mcp", "remove", "docs"]);
    assert_eq!(missing.status.code(), Some(1));
}

#[test]
fn a_stdio_server_is_added_and_listed() {
    let home = tempfile::tempdir().expect("home");
    let added = run(
        home.path(),
        &[
            "mcp",
            "add",
            "files",
            "--env",
            "ROOT=/srv",
            "--timeout",
            "20",
            "--",
            "fixture-server",
            "--root",
            "/srv",
        ],
    );
    assert_eq!(added.status.code(), Some(0), "{}", stderr(&added));

    let listed = run(home.path(), &["mcp", "list"]);
    assert_eq!(listed.status.code(), Some(0), "{}", stderr(&listed));
    assert!(
        stdout(&listed).contains("files  stdio  fixture-server --root /srv"),
        "{}",
        stdout(&listed)
    );

    let json = run(home.path(), &["mcp", "list", "--json"]);
    let value: serde_json::Value = serde_json::from_slice(&json.stdout).expect("JSON");
    assert_eq!(value[0]["name"], "files");
    assert_eq!(value[0]["transport"], "stdio");
    assert_eq!(value[0]["timeout"], 20);
}

#[test]
fn a_literal_header_is_written_with_a_warning() {
    let home = tempfile::tempdir().expect("home");
    let added = run(
        home.path(),
        &[
            "mcp",
            "add",
            "docs",
            "--url",
            "https://mcp.example.test/mcp",
            "--header",
            "Authorization: Bearer abc123",
        ],
    );
    assert_eq!(added.status.code(), Some(0), "{}", stderr(&added));
    assert!(stderr(&added).contains("plain text"), "{}", stderr(&added));
}

#[test]
fn a_bad_name_or_shape_is_a_usage_error_and_writes_nothing() {
    let home = tempfile::tempdir().expect("home");
    let bad_name = run(
        home.path(),
        &["mcp", "add", "a.b", "--url", "https://a.test/mcp"],
    );
    assert_eq!(bad_name.status.code(), Some(2));
    let no_transport = run(home.path(), &["mcp", "add", "docs"]);
    assert_eq!(no_transport.status.code(), Some(2));
    assert!(!home.path().join("config.toml").exists());
}

#[test]
fn an_empty_list_says_how_to_add_one() {
    let home = tempfile::tempdir().expect("home");
    let listed = run(home.path(), &["mcp", "list"]);
    assert_eq!(listed.status.code(), Some(0));
    assert!(
        stdout(&listed).contains("niki mcp add"),
        "{}",
        stdout(&listed)
    );
}
