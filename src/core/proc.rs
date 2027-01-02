//! The runa processes module.
//!
//! The [spawn_fd_query] function uses the fd command-line tool to perform a file search
//! in the specified base directory. It then applies fuzzy matching using the
//! fuzzy_matcher crate to filter and score the results based on the provided query.
//!
//! The module also includes a [preview_bat] function that uses the bat command-line tool
//! to preview the contents of a file, returning a specified number of lines from the file.
//! This function is used by core/workers.rs to provide file previews in the UI.
//! Falls back to internal core/preview::safe_read_preview if bat is not available or throws and error.
//!
//! The module also includes [complete_dirs_with_fd] function to enable the move file function to have
//! auto-completion of paths via fd.

use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Read};
use std::path::{MAIN_SEPARATOR, Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;

use crate::utils::{os, path};

/// Most bytes read from a preview command, so a tool can never fill up the memory.
const PREVIEW_COMMAND_MAX_BYTES: u64 = 1024 * 1024;

/// Most bytes kept of a single preview line.
const PREVIEW_LINE_MAX_BYTES: usize = 4 * 1024;

/// Resets the styling.
const ANSI_RESET: &str = "\x1b[0m";

#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[cfg(unix)]
const ROOT_EXCLUDES: &[&str] = &["/proc", "/sys", "/dev", "/run"];

const MAX_FALLBACK_QUERY_CHARS: usize = 64;

/// A list of common directories and files to exclude from the search.
/// This helps to speed up the search and avoid irrelevant results.
#[rustfmt::skip]
const EXCLUDES: &[&str] = &[
    ".git", ".hg", ".svn", ".rustup", ".cargo", "target", "node_modules", "dist",
    "venv", ".venv", "__pycache__", ".DS_Store", "obj", ".cache",
];

/// A single result from the find function.
#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) struct FindResult {
    relative: String,
}

impl FindResult {
    pub(crate) fn new(relative: String) -> Self {
        Self { relative }
    }

    pub(crate) fn relative(&self) -> &str {
        &self.relative
    }

    pub(crate) fn full_path(&self, base_dir: &Path) -> PathBuf {
        base_dir.join(self.relative.trim_end_matches('/'))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct MatchScore {
    pub(crate) tier: u8,
    pub(crate) score: i64,
    pub(crate) depth: u16,
}

pub(crate) struct FindQuery {
    raw: String,
    lower_ascii: Option<Vec<u8>>,
    has_sep: bool,
    has_upper: bool,
}

impl FindQuery {
    pub(crate) fn new(query: &str) -> Self {
        let raw = path::normalize_separators(query).into_owned();
        let lower_ascii = raw
            .is_ascii()
            .then(|| raw.bytes().map(|b| b.to_ascii_lowercase()).collect());

        let has_sep = raw.contains('/');
        let has_upper = raw.chars().any(char::is_uppercase);

        Self {
            raw,
            lower_ascii,
            has_sep,
            has_upper,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(crate) fn can_narrow_from(&self, prev: &Self) -> bool {
        !prev.raw.is_empty() && self.has_sep == prev.has_sep && self.raw.starts_with(&prev.raw)
    }
}

#[inline]
fn is_subseq_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let Some(&first) = needle_lower.first() else {
        return true;
    };

    let mut ni = 0;
    let mut target = first;

    for &b in haystack {
        if b.to_ascii_lowercase() == target {
            ni += 1;
            let Some(&next) = needle_lower.get(ni) else {
                return true;
            };

            target = next;
        }
    }

    false
}

pub(crate) fn score_path(
    matcher: &SkimMatcherV2,
    rel_path: &str,
    query: &FindQuery,
) -> Option<MatchScore> {
    if query.is_empty() {
        return None;
    }

    let trimmed = rel_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return None;
    }

    if let Some(needle) = query.lower_ascii.as_deref()
        && !is_subseq_ascii_icase(trimmed.as_bytes(), needle)
    {
        return None;
    }

    let depth = trimmed
        .bytes()
        .filter(|&b| b == b'/')
        .count()
        .min(u16::MAX as usize) as u16;

    if query.has_sep {
        let score = matcher.fuzzy_match(trimmed, &query.raw)?;
        return Some(MatchScore {
            tier: 1,
            score,
            depth,
        });
    }

    let file_name = trimmed.rsplit('/').next().unwrap_or(trimmed);
    let exact = if query.has_upper {
        file_name == query.raw
    } else if query.lower_ascii.is_some() {
        file_name.eq_ignore_ascii_case(&query.raw)
    } else {
        file_name.to_lowercase() == query.raw.to_lowercase()
    };

    if exact {
        return Some(MatchScore {
            tier: 3,
            score: 0,
            depth,
        });
    }

    if let Some(score) = matcher.fuzzy_match(file_name, &query.raw) {
        return Some(MatchScore {
            tier: 2,
            score,
            depth,
        });
    }

    let score = matcher.fuzzy_match(trimmed, &query.raw)?;
    Some(MatchScore {
        tier: 1,
        score,
        depth,
    })
}

fn build_fd_subseq_pattern(query: &str) -> String {
    let mut out = String::with_capacity(query.len().min(MAX_FALLBACK_QUERY_CHARS) * 3);
    for (i, ch) in query.chars().take(MAX_FALLBACK_QUERY_CHARS).enumerate() {
        if i > 0 {
            out.push_str(".*");
        }
        if matches!(
            ch,
            '\\' | '.' | '+' | '*' | '?' | '(' | ')' | '|' | '[' | ']' | '{' | '}' | '^' | '$'
        ) {
            out.push('\\');
        }

        out.push(ch);
    }
    out
}

fn build_fd_command(base_dir: &Path, show_hidden: bool) -> io::Result<Command> {
    let fd_bin = os::fd_binary()?;

    let mut cmd = Command::new(fd_bin);
    cmd.current_dir(base_dir)
        .arg("--type")
        .arg("f")
        .arg("--type")
        .arg("d")
        .arg("--strip-cwd-prefix")
        .arg("--print0")
        .arg("--color")
        .arg("never");

    if show_hidden {
        cmd.arg("--hidden");
    }
    for excl in EXCLUDES {
        cmd.arg("--exclude").arg(excl);
    }

    #[cfg(unix)]
    if base_dir == Path::new("/") {
        for excl in ROOT_EXCLUDES {
            cmd.arg("--exclude").arg(excl);
        }
    }

    Ok(cmd)
}

pub(crate) fn spawn_fd_query(
    base_dir: &Path,
    show_hidden: bool,
    query: &FindQuery,
) -> io::Result<Child> {
    let mut cmd = build_fd_command(base_dir, show_hidden)?;
    if query.has_sep {
        cmd.arg("--full-path");
    }
    if query.has_upper {
        cmd.arg("--case-sensitive");
    } else {
        cmd.arg("--ignore-case");
    }

    let pattern = build_fd_subseq_pattern(&query.raw);
    cmd.arg("--")
        .arg(&pattern)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| io::Error::other("fd/fdfind execution failed"))
}

/// Use bat to preview a file at the given path, returning up to max_lines of output
/// Uses the provided bat_args for customization.
///
/// Returns a vector of strings, each representing a line from the file preview.
pub(crate) fn preview_bat(
    path: &Path,
    max_lines: usize,
    bat_args: &[OsString],
    scroll: usize,
) -> Result<Vec<String>, io::Error> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }

    let bat_bin = os::bat_binary()?;

    let start = scroll + 1;
    let end = scroll + max_lines;

    let mut cmd = Command::new(bat_bin);
    cmd.args(bat_args)
        .arg(format!("--line-range={start}:{end}"))
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    own_process_group(&mut cmd);

    let mut proc = cmd.spawn()?;
    let lines = proc
        .stdout
        .take()
        .map(|stdout| read_preview_lines(stdout, max_lines))
        .unwrap_or_default();

    kill_process_tree(&mut proc);

    if lines.is_empty() {
        return Err(io::Error::other("bat produced no output"));
    }

    Ok(lines)
}

pub(crate) fn cfi_protocol() -> Option<String> {
    let cfi_bin = os::cfi_binary().ok()?;
    let output = Command::new(cfi_bin)
        .arg("--detect")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let proto = String::from_utf8(output.stdout).ok()?;
    let proto = proto.trim();
    (!proto.is_empty()).then(|| proto.to_string())
}

pub(crate) fn preview_cfi(
    path: &Path,
    area_arg: &str,
    cell_px: Option<(u16, u16)>,
    id: Option<u32>,
    max_bytes: usize,
) -> io::Result<Vec<u8>> {
    let cfi_bin = os::cfi_binary()?;

    let mut cmd = Command::new(cfi_bin);
    cmd.arg("--fast").arg("--area").arg(area_arg);
    if let Some((w, h)) = cell_px {
        cmd.arg("--cell-px").arg(format!("{w}x{h}"));
    }
    if let Some(id) = id {
        cmd.arg("--id").arg(id.to_string());
    }
    cmd.arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    own_process_group(&mut cmd);

    let mut proc = cmd.spawn()?;
    let mut bytes = Vec::new();
    let limit = (max_bytes as u64).saturating_add(1);

    if let Some(stdout) = proc.stdout.take() {
        let _ = stdout.take(limit).read_to_end(&mut bytes);
    }

    if bytes.len() > max_bytes {
        kill_process_tree(&mut proc);
        return Err(io::Error::other("cfi output exceeded byte cap"));
    }

    let status = proc.wait()?;
    if !status.success() || bytes.is_empty() {
        return Err(io::Error::other("cfi produced no output"));
    }

    Ok(bytes)
}

pub(crate) fn preview_command(
    programm: &OsStr,
    args: &[OsString],
    dir: Option<&Path>,
    max_lines: usize,
    timeout: Duration,
) -> io::Result<Vec<String>> {
    if max_lines == 0 {
        return Ok(Vec::new());
    }

    let mut cmd = Command::new(programm);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    if let Some(dir) = dir {
        cmd.current_dir(dir);
    }
    own_process_group(&mut cmd);

    let mut proc = cmd.spawn()?;
    let Some(stdout) = proc.stdout.take() else {
        kill_process_tree(&mut proc);
        return Err(io::Error::other("preview command has no output"));
    };

    let (line_tx, line_rx) = crossbeam_channel::bounded(max_lines);
    thread::spawn(move || {
        let mut reader = io::BufReader::new(stdout.take(PREVIEW_COMMAND_MAX_BYTES));
        let mut buf = Vec::new();

        while matches!(reader.read_until(b'\n', &mut buf), Ok(read) if read > 0) {
            let line = String::from_utf8_lossy(&buf);
            if line_tx
                .send(line.trim_end_matches(['\r', '\n']).to_owned())
                .is_err()
            {
                break;
            }

            buf.clear();
        }
    });

    let deadline = Instant::now() + timeout;
    let mut lines = Vec::with_capacity(max_lines);
    while lines.len() < max_lines {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let Ok(line) = line_rx.recv_timeout(remaining) else {
            break;
        };

        lines.push(line);
    }

    kill_process_tree(&mut proc);

    if lines.is_empty() {
        return Err(io::Error::other("preview command printed nothing"));
    }

    Ok(lines)
}

/// Auto completion of directories
/// Used by MoveFile inputmode to autocomplete the directory paths.
pub(crate) fn complete_dirs_with_fd(
    base_dir: &Path,
    prefix: &str,
    show_hidden: bool,
) -> Result<Vec<String>, io::Error> {
    let fd_bin = os::fd_binary()?;

    let mut cmd = Command::new(fd_bin);
    cmd.arg("--type").arg("d").arg("--max-depth").arg("1");
    if show_hidden {
        cmd.arg("--hidden");
    }

    let pattern = format!("^{}", prefix);
    cmd.arg(&pattern).arg(base_dir);
    let output = cmd.output()?;

    if !output.status.success() {
        return Err(io::Error::other(format!(
            "fd exited with status: {:?}",
            output.status
        )));
    }

    let mut dirs: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|s| s.trim_end_matches(MAIN_SEPARATOR).to_string())
        .collect();
    dirs.sort_unstable_by_key(|a| a.to_lowercase());

    Ok(dirs)
}

/// Starts the command in a process group of its own, so [kill_process_tree] stops all.
/// Does nothing on windows.
pub(crate) fn own_process_group(cmd: &mut Command) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(not(unix))]
    let _ = cmd;
}

/// Stops the entire process tree
pub(crate) fn kill_process_tree(proc: &mut Child) {
    #[cfg(unix)]
    {
        use rustix::process::{Pid, Signal, kill_process_group};
        let _ = kill_process_group(Pid::from_child(proc), Signal::KILL);
    }

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        if matches!(proc.try_wait(), Ok(None)) {
            let _ = Command::new("taskkill.exe")
                .args(["/T", "/F", "/PID", &proc.id().to_string()])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }

    let _ = proc.kill();
    let _ = proc.wait();
}

/// Reads up to max_lines lines of preview output.
fn read_preview_lines(reader: impl Read, max_lines: usize) -> Vec<String> {
    let mut reader = io::BufReader::new(reader.take(PREVIEW_COMMAND_MAX_BYTES));
    let mut lines = Vec::with_capacity(max_lines);
    let mut line = Vec::with_capacity(256);
    let mut cut = false;

    while lines.len() < max_lines {
        let chunk = match reader.fill_buf() {
            Ok([]) => break,
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };

        let newline = chunk.iter().position(|&b| b == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        let room = PREVIEW_LINE_MAX_BYTES.saturating_sub(line.len());
        line.extend_from_slice(&part[..part.len().min(room)]);
        cut |= part.len() > room;

        let used = part.len() + usize::from(newline.is_some());
        reader.consume(used);

        if newline.is_some() {
            lines.push(finish_preview_line(&line, cut));
            line.clear();
            cut = false;
        }
    }

    if !line.is_empty() && lines.len() < max_lines {
        lines.push(finish_preview_line(&line, cut));
    }

    lines
}

/// Turns the raw bytes of a preview line into a string.
fn finish_preview_line(mut bytes: &[u8], cut: bool) -> String {
    if cut {
        if let Err(e) = std::str::from_utf8(bytes)
            && e.error_len().is_none()
        {
            bytes = &bytes[..e.valid_up_to()];
        }
        while let Some(esc) = bytes.iter().rposition(|&b| b == 0x1b)
            && !is_complete_escape(&bytes[esc..])
        {
            bytes = &bytes[..esc];
        }
    }

    let mut line = String::from_utf8_lossy(bytes).into_owned();
    if line.ends_with('\r') {
        line.pop();
    }
    if cut && line.contains('\x1b') {
        line.push_str(ANSI_RESET);
    }
    line
}

fn is_complete_escape(seq: &[u8]) -> bool {
    match seq.get(1) {
        None => false,
        Some(b'[') => seq[2..].iter().any(|b| (0x40..=0x7e).contains(b)),
        Some(b']') => seq[2..].contains(&0x07) || seq[2..].windows(2).any(|w| w == b"\x1b\\"),
        Some(_) => true,
    }
}

/// Integration tests for proc
#[cfg(test)]
mod tests {
    use super::*;

    use std::fs;
    use std::io::Write;
    use tempfile::tempdir;

    /// Checks if the `fd` command-line tool is available in the system.
    /// Returns true if `fd` is found, otherwise false.
    /// Uses runa's PATH resolver to check for the presence of `fd`.
    fn fd_available() -> bool {
        os::fd_binary().is_ok()
    }

    fn bat_available() -> bool {
        os::bat_binary().is_ok()
    }

    /// Macro to skip tests if `fd` is not available.
    macro_rules! skip_if_no_fd {
        () => {
            if !fd_available() {
                return Ok(());
            }
        };
    }

    /// Macro to skip tests if `bat` is not available.
    macro_rules! skip_if_no_bat {
        () => {
            if !bat_available() {
                return Ok(());
            }
        };
    }

    #[test]
    fn preview_lines_cap_a_huge_single_line() {
        let huge = vec![b'a'; 50 * 1024 * 1024];
        let lines = read_preview_lines(io::Cursor::new(huge), 10);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].len(), PREVIEW_LINE_MAX_BYTES);
    }

    #[test]
    fn preview_lines_stop_at_max_lines_and_strip_cr() {
        let lines = read_preview_lines(io::Cursor::new(b"one\r\ntwo\nthree\n".to_vec()), 2);
        assert_eq!(lines, ["one", "two"]);
    }

    #[test]
    fn score_path_ranks_exact_and_filename_above_path_matches() {
        let matcher = SkimMatcherV2::default();
        let query = FindQuery::new("runa.toml");

        let exact = score_path(&matcher, ".config/runa/runa.toml", &query).unwrap();
        let fuzzy_name = score_path(&matcher, "assets/config/runa_full.toml", &query).unwrap();
        let path_only = score_path(&matcher, "dev/runa.d/to_ml.txt", &query).unwrap();

        assert_eq!(exact.tier, 3);
        assert_eq!(fuzzy_name.tier, 2);
        assert_eq!(path_only.tier, 1);
        assert_eq!(exact.depth, 2);
    }

    #[test]
    fn score_path_handles_path_queries_and_empty_query() {
        let matcher = SkimMatcherV2::default();
        let empty = FindQuery::new("");
        assert!(score_path(&matcher, "src/main.rs", &empty).is_none());

        let path_query = FindQuery::new("core/proc");
        let matched = score_path(&matcher, "src/core/proc.rs", &path_query);
        assert!(matched.is_some());
        assert!(score_path(&matcher, "src/app/actions.rs", &path_query).is_none());
    }

    #[test]
    fn build_fd_subseq_pattern_escapes_regex_meta() {
        assert_eq!(
            build_fd_subseq_pattern("runa.toml"),
            r"r.*u.*n.*a.*\..*t.*o.*m.*l"
        );
        assert_eq!(build_fd_subseq_pattern("a+b"), r"a.*\+.*b");
    }

    #[test]
    fn preview_bat_basic() -> Result<(), Box<dyn std::error::Error>> {
        skip_if_no_bat!();

        let dir = tempdir()?;
        let file_path = dir.path().join("hello.txt");
        let mut file = fs::File::create(&file_path)?;
        writeln!(file, "line one")?;
        writeln!(file, "line two")?;
        writeln!(file, "line three")?;

        let preview = preview_bat(&file_path, 2, &[], 0)?;
        assert_eq!(preview.len(), 2);
        assert!(
            preview.iter().any(|line| line.contains("line one")),
            "Preview missing expected content"
        );
        assert!(
            preview.iter().any(|line| line.contains("line two")),
            "Preview missing expected content"
        );

        Ok(())
    }

    #[test]
    fn preview_bat_nonexistent_file() -> Result<(), Box<dyn std::error::Error>> {
        skip_if_no_bat!();

        let dir = tempfile::tempdir()?;
        let bad_path = dir.path().join("does_not_exist.txt");
        let result = preview_bat(&bad_path, 2, &[], 0);

        assert!(result.is_err(), "Expected error for missing file");
        Ok(())
    }

    #[test]
    fn complete_dirs_with_fd_sandboxed() -> Result<(), Box<dyn std::error::Error>> {
        skip_if_no_fd!();

        let dir = tempdir()?;
        let base_path = dir.path();

        let dirs_to_create = ["photos", "documents", ".hidden_dir"];
        for dir_name in &dirs_to_create {
            std::fs::create_dir(base_path.join(dir_name))?;
        }

        std::fs::write(base_path.join("not_a_dir.txt"), "hello")?;

        let results = complete_dirs_with_fd(base_path, "p", true)?;

        assert!(
            results.iter().any(|r| r.contains("photos")),
            "Should find 'photos'"
        );
        assert!(
            !results.iter().any(|r| r.contains("documents")),
            "Should not find 'documents'"
        );
        assert!(
            !results.iter().any(|r| r.contains("not_a_dir")),
            "Should not find files"
        );

        let all_results = complete_dirs_with_fd(base_path, "", true)?;
        assert!(all_results.len() >= 2);

        Ok(())
    }
}
