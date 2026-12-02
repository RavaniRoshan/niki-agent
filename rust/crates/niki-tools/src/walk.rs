use std::path::{Path, PathBuf};

use niki_workspace::Walker;

use crate::io_error;

/// Every regular file below `start`, sorted, as absolute paths.
///
/// `.gitignore` files (nested ones and negation included) and the built-in
/// skipped directories apply below `start`; `start` itself is searched even
/// when it is ignored, because the caller named it. Symlinks are not followed.
pub(crate) fn files(root: &Path, start: &Path) -> Result<Vec<PathBuf>, crate::ToolError> {
    let walker = Walker::new(root);
    let relative = walker
        .files(start)
        .map_err(|source| io_error(start, source))?;
    Ok(relative.into_iter().map(|path| root.join(path)).collect())
}
