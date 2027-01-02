//! Archive tree preview builder.
//!
//! Runs the configured archiver lister via core::proc and turns the listed paths into the intendted
//! [TreeRow] entries for the preview pane.

use std::ffi::{OsStr, OsString};
use std::path::Path;

use crate::core::proc;
use crate::utils::{os, timings};

/// One row of a tree preview.
#[derive(Debug, Clone)]
pub(crate) struct TreeRow {
    buf: Box<str>,
    name_len: usize,
    depth: usize,
    is_dir: bool,
}

impl TreeRow {
    fn new(name: &str, depth: usize, is_dir: bool) -> Self {
        let ext = name
            .rsplit_once('.')
            .filter(|(base, ext)| !is_dir && !base.is_empty() && !ext.is_empty())
            .map_or("", |(_, ext)| ext);

        let mut buf = String::with_capacity(name.len() + ext.len());
        buf.push_str(name);
        buf.extend(ext.chars().flat_map(char::to_lowercase));

        Self {
            buf: buf.into_boxed_str(),
            name_len: name.len(),
            depth,
            is_dir,
        }
    }

    crate::getters! {
        depth: usize,
        is_dir: bool,
    }

    pub(crate) fn name(&self) -> &str {
        &self.buf[..self.name_len]
    }

    pub(crate) fn ext(&self) -> Option<&str> {
        let ext = &self.buf[self.name_len..];
        (!ext.is_empty()).then_some(ext)
    }
}

/// Lists the content of an archive as tree rows.
///
/// # Returns
/// The archives tree or None if its not a regular file or the lister program fails. Will fallback
/// to text.
pub(super) fn archive_rows(
    path: &Path,
    program: &OsStr,
    args: &[OsString],
    dir: Option<&Path>,
    scroll: usize,
    read_lines: usize,
) -> Option<Vec<TreeRow>> {
    if !os::is_regular_file(path) {
        return None;
    }

    let timeout = timings::delay::PREVIEW_COMMAND_TIMEOUT;
    let paths = proc::preview_command(program, args, dir, scroll + read_lines, timeout).ok()?;
    let mut rows = tree_rows(&paths);
    rows.drain(..scroll.min(rows.len()));
    Some(rows)
}

/// Builds the tree rows from a list of paths.
///
/// Each directory gets one row before the first entry.
/// Paths under the same directories share the rows so paths should be grouped by directory.
/// Ignores the leading `./`
fn tree_rows(paths: &[String]) -> Vec<TreeRow> {
    let mut rows = Vec::with_capacity(paths.len());
    let mut open: Vec<&str> = Vec::new();

    for path in paths {
        let path = path.trim_start_matches("./").trim_start_matches('/');
        if path.is_empty() || path.ends_with('/') {
            continue;
        }

        let (dirs, file) = path.rsplit_once('/').unwrap_or(("", path));
        let parts = || {
            dirs.split('/')
                .filter(|part| !part.is_empty() && *part != ".")
        };

        let shared = open
            .iter()
            .zip(parts())
            .take_while(|(open, part)| *open == part)
            .count();
        open.truncate(shared);

        for dir in parts().skip(shared) {
            rows.push(TreeRow::new(dir, open.len(), true));
            open.push(dir);
        }
        rows.push(TreeRow::new(file, open.len(), false));
    }

    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_builds_folders_from_file_paths() {
        let paths: Vec<String> = ["docs/", "pkg/src/a.rs", "pkg/B.MD", "docs/c.md"]
            .iter()
            .map(|p| p.to_string())
            .collect();
        let tree = tree_rows(&paths);
        let rows: Vec<_> = tree
            .iter()
            .map(|row| (row.name(), row.depth(), row.is_dir(), row.ext()))
            .collect();

        assert_eq!(
            rows,
            [
                ("pkg", 0, true, None),
                ("src", 1, true, None),
                ("a.rs", 2, false, Some("rs")),
                ("B.MD", 1, false, Some("md")),
                ("docs", 0, true, None),
                ("c.md", 1, false, Some("md")),
            ]
        );
    }
}
