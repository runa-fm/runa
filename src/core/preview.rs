//! Preview conent logic.
//!
//! Builds what the preview pane will show for a file.
//! Text lines from `bat` or the internal [safe_read_preview] or tree rows form an archive lister.
//! Preview worker calls [load] once.

mod archive;
mod image;

pub(crate) use archive::TreeRow;
pub(crate) use image::{
    ImageArea, ImageMode, ImageProtocol, MAX_IMAGE_OUTPUT_BYTES, RenderedImage, can_load_image,
    is_image_path,
};

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{BufReader, ErrorKind, Read, Seek};
use std::path::{Path, PathBuf};

use unicode_width::UnicodeWidthChar;

use crate::core::proc;
use crate::utils::os;

const DENY: &[&str] = &["a", "lib", "ilk", "h5", "zip", "gz", "tar", "pdb"];

#[rustfmt::skip]
const TEMP_EXTS: &[&str] = &[
    "crdownload", "part", "partial", "download", "opdownload",
    "aria2", "tmp", "temp", "swp", "swo", "swx",
];

/// Minimum number of lines shown in any preview
const MIN_PREVIEW_LINES: usize = 3;

/// Maximum file size allowed for preview (5gb)
const MAX_PREVIEW_SIZE: u64 = 5_000 * 1024 * 1024;

/// Number of bytes to peek from file start for header checks (eg. PNG, ZIP, etc..)
const HEADER_PEEK_BYTES: usize = 8;

const PDF_MAGIC: &[u8] = b"%PDF-";

/// Bytes to peek for null bytes in binary detections
const BINARY_PEEK_BYTES: usize = 1024;

/// Size of the buffer used to read files for previews.
const READ_BUFFER_SIZE: usize = 64 * 1024;

const INITIAL_LINE_CAPACITY: usize = 256;

/// Maximum bytes kept per preview lines.
/// Longer lines are cut to keep previews for minified files fast.
const MAX_LINE_BYTES: usize = 1024;

/// Message shown instead of a preview for anything that is not a regular file.
const NOT_REGULAR_FILE_MSG: &str = "[Not a regular file - preview skipped]";

/// Message shown instead of a preview for binary files.
const BINARY_FILE_PREVIEW_MSG: &str = "[Binary file - preview hidden]";

/// Supported modes for a file preview
///
/// Internal uses the builin [safe_read_preview] reader.
/// Bat runs `bat` with set arguments.
/// Archive runs the set lister programm with args in a dir and shows the paths as a tree.
pub(crate) enum PreviewMode {
    Internal,
    Bat {
        args: Vec<OsString>,
    },
    Archive {
        program: OsString,
        args: Vec<OsString>,
        dir: Option<PathBuf>,
    },
}

/// Preview content for the preview pane.
#[derive(Debug, Clone)]
pub(crate) enum PreviewLines {
    Text(Vec<String>),
    Tree(Vec<TreeRow>),
    Image(RenderedImage),
}

/// Loads the preview content of a path and chooses the source by [PreviewMode].
///
/// Temp files get a notice, archives their tree rows (if enabled) and any failure falls back to
/// [PreviewMode::Internal]
///
/// # Returns
/// The preview lines and whenever the preview is at the end of content.
pub(crate) fn load(
    path: &Path,
    mode: &PreviewMode,
    max_lines: usize,
    pane_width: usize,
    tab_width: usize,
    scroll: usize,
) -> (PreviewLines, bool) {
    let read_lines = max_lines + 1;

    let mut lines = if is_temp_file(path) {
        PreviewLines::Text(vec![sanitize_to_exact_width(
            "[Temporary file - preview skipped]",
            pane_width,
            tab_width,
        )])
    } else if let PreviewMode::Archive { program, args, dir } = &mode
        && let Some(rows) =
            archive::archive_rows(path, program, args, dir.as_deref(), scroll, read_lines)
    {
        PreviewLines::Tree(rows)
    } else {
        PreviewLines::Text(match mode {
            PreviewMode::Internal | PreviewMode::Archive { .. } => {
                safe_read_preview(path, read_lines, pane_width, tab_width, scroll)
            }
            PreviewMode::Bat { args } => {
                if !os::is_regular_file(path) || is_preview_deny(path) {
                    safe_read_preview(path, read_lines, pane_width, tab_width, scroll)
                } else {
                    match proc::preview_bat(path, read_lines, args.as_slice(), scroll) {
                        // Bat preview succeeded
                        // If bat fails, fallback to internal preview
                        // If bat is not installed or returns error, we fallback to internal preview
                        Ok(lines) => lines,
                        Err(_) => {
                            safe_read_preview(path, read_lines, pane_width, tab_width, scroll)
                        }
                    }
                }
            }
        })
    };

    let is_eof = match &mut lines {
        PreviewLines::Text(lines) => split_eof(lines, max_lines),
        PreviewLines::Tree(rows) => split_eof(rows, max_lines),
        PreviewLines::Image(_) => true,
    };

    (lines, is_eof)
}

/// Calculating the pane widht and clean the output to the widht of the pane
/// by removing control characters, expanding tabs to 4 spaces,
/// and truncating or padding the string to fit exactly.
///
/// # Returns
/// A sanitized string that fits exactly within the specified pane width.
fn sanitize_to_exact_width(line: &str, pane_width: usize, tab_width: usize) -> String {
    let tab_width = tab_width.max(1);
    let mut out = String::with_capacity(pane_width);
    let mut current_w = 0;

    for ch in line.chars() {
        if ch == '\t' {
            let space_count = tab_width - (current_w % tab_width);
            if current_w + space_count > pane_width {
                break;
            }
            for _ in 0..space_count {
                out.push(' ');
            }
            current_w += space_count;
            continue;
        }

        if ch.is_control() {
            continue;
        }

        let ch_width = UnicodeWidthChar::width(ch).unwrap_or(0);

        if current_w + ch_width > pane_width {
            break;
        }

        out.push(ch);
        current_w += ch_width;
    }

    while current_w < pane_width {
        out.push(' ');
        current_w += 1;
    }

    out
}

/// Loads a preview for any path (directory or file), returning an error or a padded lines for
/// display.
/// large binaries/unreadable and unsupported files are replaced with a notice.
///
/// # Returns
/// A vector of strings, each representing a line from the file or directory preview.
pub(crate) fn safe_read_preview(
    path: &Path,
    max_lines: usize,
    pane_width: usize,
    tab_width: usize,
    scroll: usize,
) -> Vec<String> {
    let max_lines = std::cmp::max(max_lines, MIN_PREVIEW_LINES);

    if !os::is_regular_file(path) {
        return vec![sanitize_to_exact_width(
            NOT_REGULAR_FILE_MSG,
            pane_width,
            tab_width,
        )];
    }

    // File Read and binary Check
    match File::open(path) {
        Ok(mut file) => {
            if let Ok(metadata) = file.metadata() {
                if !metadata.is_file() {
                    return vec![sanitize_to_exact_width(
                        NOT_REGULAR_FILE_MSG,
                        pane_width,
                        tab_width,
                    )];
                }

                if metadata.len() > MAX_PREVIEW_SIZE {
                    return vec![sanitize_to_exact_width(
                        "[File too large for preview]",
                        pane_width,
                        tab_width,
                    )];
                }
            }

            // Peek for null bytes to detect binary files
            let mut buffer = [0u8; BINARY_PEEK_BYTES];
            let n = file.read(&mut buffer).unwrap_or(0);

            let header_len = std::cmp::min(n, HEADER_PEEK_BYTES);
            let header = &buffer[..header_len];

            if header.starts_with(PDF_MAGIC) {
                return vec![sanitize_to_exact_width(
                    BINARY_FILE_PREVIEW_MSG,
                    pane_width,
                    tab_width,
                )];
            }

            if buffer[..n].contains(&0) {
                return vec![sanitize_to_exact_width(
                    BINARY_FILE_PREVIEW_MSG,
                    pane_width,
                    tab_width,
                )];
            }

            // Rewind to start for full read
            let _ = file.rewind();

            let mut reader = BufReader::with_capacity(READ_BUFFER_SIZE, file);
            let mut buf = [0u8; READ_BUFFER_SIZE];

            let mut preview_lines = Vec::with_capacity(max_lines);
            let mut current_line = Vec::with_capacity(INITIAL_LINE_CAPACITY);

            let mut line_idx = 0usize;
            let mut collected = 0usize;

            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };

                for &b in &buf[..n] {
                    if b == b'\n' {
                        if line_idx >= scroll {
                            if let Some(&last) = current_line.last()
                                && last == b'\r'
                            {
                                current_line.pop();
                            }

                            let line = String::from_utf8_lossy(&current_line);
                            preview_lines
                                .push(sanitize_to_exact_width(&line, pane_width, tab_width));
                            collected += 1;

                            if collected >= max_lines {
                                return preview_lines;
                            }
                        }

                        current_line.clear();
                        line_idx += 1;
                    } else {
                        if current_line.len() < MAX_LINE_BYTES {
                            current_line.push(b);
                        }
                    }
                }
            }

            if !current_line.is_empty() && line_idx >= scroll && collected < max_lines {
                if current_line.last() == Some(&b'\r') {
                    current_line.pop();
                }
                let line = String::from_utf8_lossy(&current_line);
                preview_lines.push(sanitize_to_exact_width(&line, pane_width, tab_width));
            }

            if preview_lines.is_empty() {
                let msg = if scroll == 0 {
                    "[Empty file]"
                } else {
                    "[End of file]"
                };
                preview_lines.push(sanitize_to_exact_width(msg, pane_width, tab_width));
            }

            preview_lines
        }
        Err(e) => {
            let msg = match e.kind() {
                ErrorKind::PermissionDenied => "[Error: Permission Denied]",
                ErrorKind::NotFound => "[Error: File Not Found]",
                _ => {
                    return vec![sanitize_to_exact_width(
                        &format!("[Error reading file: {}]", e),
                        pane_width,
                        tab_width,
                    )];
                }
            };
            vec![sanitize_to_exact_width(msg, pane_width, tab_width)]
        }
    }
}

/// Check for file extension to deny file previews
fn is_preview_deny(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| DENY.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

/// Checks if a file is likely a temporary file based on its extension or naming patterns.
/// Will be used to exclude temp files from file previews.
fn is_temp_file(path: &Path) -> bool {
    if path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| TEMP_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
    {
        return true;
    }

    path.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|name| name.ends_with('~') || name.starts_with("~$") || name.starts_with(".~"))
}

/// Cuts lines to max_lines
///
/// # Returns
/// True when the lines are already at EOF.
fn split_eof<T>(lines: &mut Vec<T>, max_lines: usize) -> bool {
    let is_eof = lines.len() <= max_lines;
    lines.truncate(max_lines);
    is_eof
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_sanitization_and_exact_width() {
        let pane_width = 10;

        let cases = vec![
            ("short.txt", 10),
            ("very_long_filename.txt", 10),
            ("🦀_crab.rs", 10),
            ("\t_tab", 10),
        ];

        for (input, expected_width) in cases {
            let result = sanitize_to_exact_width(input, pane_width, 4);

            let actual_width = unicode_width::UnicodeWidthStr::width(result.as_str());

            assert_eq!(
                actual_width, expected_width,
                "Failed to produce exact width for input: '{}'. Result was: '{}' (width: {})",
                input, result, actual_width
            );

            assert!(
                !result.chars().any(|c| c.is_control() && c != ' '),
                "Result contains control characters: {:?}",
                result
            );
        }
    }
}
