//! Commit one edit to `config.toml` atomically, refusing to overwrite a change.
//!
//! The settings screen reads the file when it opens, then writes one key per
//! keystroke. Two hazards follow from that: a person (or another program) may
//! edit the file between those writes, and a half-written file would lose
//! every setting at the next launch. This module answers both:
//!
//! * the caller passes the bytes it last read; if the file no longer matches,
//!   the write is refused as a [`Update::Conflict`] instead of silently
//!   replacing someone else's edit, and
//! * the new text lands in a temporary file beside the original and is renamed
//!   over it, so a reader sees either the old file or the new one.
//!
//! A file that cannot be read (permissions, a directory in its place) is an
//! error, never an empty configuration: writing over it would destroy whatever
//! the person could not read.

use std::fs;
use std::io;
use std::io::Write as _;
use std::path::Path;

/// What an update did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Update {
    /// The file now holds the change.
    Written,
    /// The file changed since the caller read it; nothing was written.
    Conflict,
}

/// Why an update could not be attempted or committed.
#[derive(Debug)]
pub enum WriteError {
    /// The existing file could not be read, so it was not replaced.
    Read(io::Error),
    /// The temporary file or the rename failed.
    Write(io::Error),
}

impl std::fmt::Display for WriteError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(error) => write!(formatter, "could not read the configuration: {error}"),
            Self::Write(error) => write!(formatter, "could not write the configuration: {error}"),
        }
    }
}

impl std::error::Error for WriteError {}

/// Set one `[ui]` key when the file still holds `expected`.
///
/// `expected` is the bytes the caller last read; `None` means the file was
/// absent. A file that appeared, disappeared or changed is a
/// [`Update::Conflict`] and is left untouched. The text edit itself is
/// [`crate::edit::set_ui`], so comments and unrelated tables survive.
pub fn update_ui(
    path: &Path,
    expected: Option<&[u8]>,
    key: &str,
    value: &str,
) -> Result<Update, WriteError> {
    update_with(path, expected, |text| crate::edit::set_ui(text, key, value))
}

/// Set one `[ui.workspace]` key when the file still holds `expected`.
///
/// The conflict rule is [`update_ui`]'s; the edit is
/// [`crate::edit::set_ui_workspace`], so the key lands in the sub-table and
/// comments elsewhere survive.
pub fn update_ui_workspace(
    path: &Path,
    expected: Option<&[u8]>,
    key: &str,
    value: &str,
) -> Result<Update, WriteError> {
    update_with(path, expected, |text| {
        crate::edit::set_ui_workspace(text, key, value)
    })
}

/// Read `path`, refuse a changed file, apply `edit` and write atomically.
fn update_with(
    path: &Path,
    expected: Option<&[u8]>,
    edit: impl FnOnce(&str) -> String,
) -> Result<Update, WriteError> {
    let current = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(WriteError::Read(error)),
    };
    let unchanged = match (expected, current.as_deref()) {
        (None, None) => true,
        (Some(wanted), Some(actual)) => wanted == actual,
        _ => false,
    };
    if !unchanged {
        return Ok(Update::Conflict);
    }
    let text = match current {
        Some(bytes) => String::from_utf8(bytes)
            .map_err(|error| WriteError::Read(io::Error::new(io::ErrorKind::InvalidData, error)))?,
        None => String::new(),
    };
    let next = edit(&text);
    write_atomic(path, next.as_bytes()).map_err(WriteError::Write)?;
    Ok(Update::Written)
}

/// Replace the file's text with `next` when it still holds `expected`.
///
/// The same conflict rule as [`update_ui`]: `None` means the caller read no
/// file, and a file that appeared, disappeared or changed since is left alone
/// as [`Update::Conflict`]. The write is atomic.
///
/// # Errors
///
/// Returns [`WriteError::Read`] when the file cannot be read and
/// [`WriteError::Write`] when the new text cannot be committed.
pub fn replace_text(
    path: &Path,
    expected: Option<&[u8]>,
    next: &str,
) -> Result<Update, WriteError> {
    let current = match fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(WriteError::Read(error)),
    };
    let unchanged = match (expected, current.as_deref()) {
        (None, None) => true,
        (Some(wanted), Some(actual)) => wanted == actual,
        _ => false,
    };
    if !unchanged {
        return Ok(Update::Conflict);
    }
    write_atomic(path, next.as_bytes()).map_err(WriteError::Write)?;
    Ok(Update::Written)
}

/// Write `bytes` to a temporary file beside `path`, then rename it into place.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty());
    if let Some(dir) = parent {
        fs::create_dir_all(dir)?;
    }
    let directory = parent.unwrap_or_else(|| Path::new("."));
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_owned());
    let temporary = directory.join(format!(".{name}.{}.tmp", std::process::id()));

    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        // Keep the mode of the file being replaced; a fresh configuration gets
        // the process umask, which is the same rule every other new file uses.
        if let Ok(metadata) = fs::metadata(path) {
            let _ = fs::set_permissions(&temporary, metadata.permissions());
        }
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace(&temporary, path)?;
        // Make the rename durable where the platform supports syncing a
        // directory; a failure here does not undo the write.
        if let Ok(directory) = fs::File::open(directory) {
            let _ = directory.sync_all();
        }
        Ok(())
    })();

    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Rename `from` over `to`.
///
/// Unix renames replace the destination atomically. Windows refuses to rename
/// over an existing file, so the destination is removed first; that window is
/// documented and is shorter than rewriting the file in place.
fn replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        if to.exists() {
            fs::remove_file(to)?;
        }
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }

    fn write(path: &Path, text: &str) {
        let mut file = fs::File::create(path).expect("create");
        file.write_all(text.as_bytes()).expect("write");
    }

    #[test]
    fn a_new_file_is_created_with_the_table() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        assert_eq!(
            update_ui(&path, None, "theme", "\"mono\"").expect("write"),
            Update::Written
        );
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("[ui]\ntheme = \"mono\""), "{text}");
    }

    #[test]
    fn a_matching_baseline_is_written_and_comments_survive() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        let original = "[ui]\ntheme = \"niki\" # my choice\n[mcp_servers.a]\ncommand = \"a\"\n";
        write(&path, original);
        assert_eq!(
            update_ui(&path, Some(original.as_bytes()), "theme", "\"mono\"").expect("write"),
            Update::Written
        );
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("theme = \"mono\" # my choice"), "{text}");
        assert!(text.contains("[mcp_servers.a]"), "the other table survives");
    }

    #[test]
    fn a_workspace_key_lands_in_its_sub_table_and_comments_survive() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        let original = "[ui]\ntheme = \"mono\" # keep me\n\n[models]\ndefault = \"m:x\"\n";
        write(&path, original);
        assert_eq!(
            update_ui_workspace(&path, Some(original.as_bytes()), "left_width", "30")
                .expect("write"),
            Update::Written
        );
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("[ui.workspace]\nleft_width = 30"), "{text}");
        assert!(text.contains("theme = \"mono\" # keep me"), "{text}");
        assert!(text.contains("[models]"), "{text}");
        // And the result parses as the table it claims to be.
        let config = crate::Config::from_str(&text).expect("parse");
        assert_eq!(config.workspace.left_width, Some(30));
    }

    #[test]
    fn a_workspace_write_refuses_a_changed_file() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        write(&path, "[ui.workspace]\nleft_width = 26\n");
        let stale = b"[ui.workspace]\nleft_width = 26\n".as_slice();
        write(&path, "[ui.workspace]\nleft_width = 31\n");
        assert_eq!(
            update_ui_workspace(&path, Some(stale), "left_width", "30").expect("attempt"),
            Update::Conflict
        );
        assert!(
            fs::read_to_string(&path)
                .expect("read")
                .contains("left_width = 31")
        );
    }

    #[test]
    fn a_file_changed_since_the_read_is_refused() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        write(&path, "[ui]\ntheme = \"niki\"\n");
        let stale = b"[ui]\ntheme = \"niki\"\n".as_slice();
        write(&path, "[ui]\ntheme = \"high-contrast\"\n");
        assert_eq!(
            update_ui(&path, Some(stale), "theme", "\"mono\"").expect("attempt"),
            Update::Conflict
        );
        let text = fs::read_to_string(&path).expect("read");
        assert!(
            text.contains("high-contrast"),
            "the other writer's value is untouched: {text}"
        );
    }

    #[test]
    fn a_file_that_appeared_is_a_conflict_for_an_absent_baseline() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        write(&path, "[ui]\ntheme = \"mono\"\n");
        assert_eq!(
            update_ui(&path, None, "theme", "\"niki\"").expect("attempt"),
            Update::Conflict
        );
        assert!(
            fs::read_to_string(&path)
                .expect("read")
                .contains("\"mono\"")
        );
    }

    #[test]
    fn an_unreadable_path_is_an_error_not_an_empty_config() {
        let directory = tempdir();
        let path: PathBuf = directory.path().join("config.toml");
        // A directory in the file's place cannot be read as a file.
        fs::create_dir(&path).expect("directory");
        match update_ui(&path, None, "theme", "\"mono\"") {
            Err(WriteError::Read(_)) => {}
            other => panic!("expected a read error, got {other:?}"),
        }
        assert!(path.is_dir(), "the unreadable path was not replaced");
    }

    #[test]
    fn invalid_toml_is_edited_as_text_and_never_erased() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        // The app refuses to start on this file, but the settings writer must
        // still never truncate it: every byte that is not the edited key stays.
        let original = "[ui\ntheme = \"niki\"\n[broken\nvalue = \n";
        write(&path, original);
        assert_eq!(
            update_ui(&path, Some(original.as_bytes()), "glyphs", "\"ascii\"").expect("write"),
            Update::Written
        );
        let text = fs::read_to_string(&path).expect("read");
        assert!(text.contains("[broken"), "{text}");
        assert!(text.contains("theme = \"niki\""), "{text}");
        assert!(text.contains("glyphs = \"ascii\""), "{text}");
    }

    #[cfg(unix)]
    #[test]
    fn the_file_mode_is_preserved() {
        use std::os::unix::fs::PermissionsExt;
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        write(&path, "[ui]\ntheme = \"niki\"\n");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("chmod");
        assert_eq!(
            update_ui(
                &path,
                Some(b"[ui]\ntheme = \"niki\"\n"),
                "theme",
                "\"mono\""
            )
            .expect("write"),
            Update::Written
        );
        let mode = fs::metadata(&path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[test]
    fn no_temporary_file_is_left_behind() {
        let directory = tempdir();
        let path = directory.path().join("config.toml");
        update_ui(&path, None, "theme", "\"mono\"").expect("write");
        let leftovers: Vec<_> = fs::read_dir(directory.path())
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }
}
