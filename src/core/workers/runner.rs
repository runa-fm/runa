//! Command runner for runa.
//!
//! Runs editor commands that do not need the terminal, so the TUI keeps running.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io::{self, Read};
use std::mem;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, bounded};

use crate::core::proc;
use crate::core::workers::{CommandMode, CommandTask, RunnerCommand, WorkerResponse};

/// Bytes of stderr kept for the error message.
const MESSAGE_KEEP_BYTES: usize = 4096;

/// Max lines shown in a non-modal message toast.
const MESSAGE_MAX_LINES: usize = 12;

// Max bytes kept per stream for the overlay output.
const OVERLAY_MAX_BYTES: usize = 128 * 1024;

const CANCEL_POLL: Duration = Duration::from_millis(25);

/// How long to wait for the rest of the output once the command exited.
const STREAM_GRACE: Duration = Duration::from_millis(250);

/// Stack size of the pipe reader threads.
const PIPE_READER_STACK: usize = 128 * 1024;

const PIPE_READ_CHUNK: usize = 8 * 1024;

type ActiveMap = Arc<Mutex<HashMap<u64, Sender<()>>>>;

struct ActiveCommandGuard {
    id: u64,
    active: ActiveMap,
}

impl Drop for ActiveCommandGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = self.active.lock() {
            map.remove(&self.id);
        }
    }
}

pub(super) fn start(cmd_rx: Receiver<RunnerCommand>, res_tx: Sender<WorkerResponse>) {
    thread::spawn(move || {
        let active: ActiveMap = Arc::new(Mutex::new(HashMap::new()));

        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                RunnerCommand::Run(CommandTask {
                    program,
                    args,
                    dir,
                    mode,
                }) => {
                    let name = program
                        .file_stem()
                        .unwrap_or(program.as_os_str())
                        .to_string_lossy()
                        .into_owned();

                    match spawn(&program, &args, dir.as_deref(), mode) {
                        Ok(proc) => {
                            let cancel = match mode {
                                CommandMode::Overlay { id, .. } => {
                                    let (cancel_tx, cancel_rx) = bounded(0);
                                    if let Ok(mut map) = active.lock() {
                                        map.insert(id, cancel_tx);
                                    }
                                    Some((
                                        cancel_rx,
                                        ActiveCommandGuard {
                                            id,
                                            active: Arc::clone(&active),
                                        },
                                    ))
                                }
                                CommandMode::Background { .. } | CommandMode::Message => None,
                            };
                            let res_tx = res_tx.clone();
                            thread::spawn(move || wait_for(proc, &name, mode, cancel, &res_tx));
                        }
                        Err(e) => send_spawn_error(&name, e, mode, &res_tx),
                    }
                }
                RunnerCommand::Cancel(id) => {
                    if let Ok(mut map) = active.lock() {
                        map.remove(&id);
                    }
                }
            }
        }

        if let Ok(mut map) = active.lock() {
            map.clear();
        }
    });
}

fn send_spawn_error(
    name: &str,
    err: io::Error,
    mode: CommandMode,
    res_tx: &Sender<WorkerResponse>,
) {
    let msg = format!("{name}: {err}");

    let response = match mode {
        CommandMode::Overlay { id, tab_id } => WorkerResponse::CommandOutput {
            id,
            lines: vec![msg],
            success: false,
            exit_code: None,
            truncated: false,
            tab_id,
        },
        CommandMode::Background { .. } | CommandMode::Message => WorkerResponse::Error(msg),
    };
    let _ = res_tx.send(response);
}

/// Spawns a non-terminal command with null stdin and configured stdio.
fn spawn(
    program: &Path,
    args: &[OsString],
    dir: Option<&Path>,
    mode: CommandMode,
) -> io::Result<Child> {
    let (stdout, stderr) = match mode {
        CommandMode::Background {
            check_status: false,
        } => (Stdio::null(), Stdio::null()),
        CommandMode::Background { check_status: true } => (Stdio::null(), Stdio::piped()),
        CommandMode::Message | CommandMode::Overlay { .. } => (Stdio::piped(), Stdio::piped()),
    };

    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);

    if let Some(dir) = dir {
        command.current_dir(dir);
    }

    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "never");

    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(proc::CREATE_NO_WINDOW);
    }

    proc::own_process_group(&mut command);

    command.spawn()
}

/// Bytes read from one pipe of a command.
#[derive(Default)]
struct Captured {
    bytes: Vec<u8>,
    truncated: bool,
    taken: bool,
}

/// Reads one pipe of a command on a small thread.
struct PipeCapture {
    captured: Arc<Mutex<Captured>>,
    done: Receiver<()>,
}

impl PipeCapture {
    fn spawn(mut reader: impl Read + Send + 'static, limit: usize) -> Self {
        let captured = Arc::new(Mutex::new(Captured::default()));
        let shared = Arc::clone(&captured);
        let (done_tx, done) = bounded::<()>(0);

        let _ = thread::Builder::new()
            .name("runa-cmd-pipe".into())
            .stack_size(PIPE_READER_STACK)
            .spawn(move || {
                let _done = done_tx;
                let mut buf = [0u8; PIPE_READ_CHUNK];
                loop {
                    let n = match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    };
                    let Ok(mut c) = shared.lock() else { break };
                    if !c.taken {
                        let room = limit.saturating_sub(c.bytes.len());
                        c.bytes.extend_from_slice(&buf[..n.min(room)]);
                        c.truncated |= n > room;
                    }
                }
            });

        Self { captured, done }
    }

    fn finish(self, deadline: Instant) -> (Vec<u8>, bool) {
        let _ = self.done.recv_deadline(deadline);
        let Ok(mut c) = self.captured.lock() else {
            return Default::default();
        };
        c.taken = true;
        (mem::take(&mut c.bytes), c.truncated)
    }
}

impl Drop for PipeCapture {
    fn drop(&mut self) {
        if let Ok(mut c) = self.captured.lock() {
            c.taken = true;
            c.bytes = Vec::new();
        }
    }
}

/// Waits for the command to exit.
///
/// # Returns
/// None when the command was cancelled.
fn wait_proc(proc: &mut Child, cancel: Option<&Receiver<()>>) -> Option<io::Result<ExitStatus>> {
    let Some(cancel) = cancel else {
        return Some(proc.wait());
    };

    loop {
        match proc.try_wait() {
            Ok(Some(status)) => return Some(Ok(status)),
            Ok(None) => {}
            Err(e) => return Some(Err(e)),
        }
        match cancel.recv_timeout(CANCEL_POLL) {
            Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                proc::kill_process_tree(proc);
                return None;
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }
}

fn first_non_empty_line(bytes: &[u8]) -> Option<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned)
}

fn collect_message_lines(primary: &[u8], fallback: &[u8], truncated: bool) -> Option<String> {
    let source = if primary.iter().any(|b| !b.is_ascii_whitespace()) {
        primary
    } else {
        fallback
    };

    let text = String::from_utf8_lossy(source);
    let mut lines = text
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty());

    let mut kept: Vec<&str> = lines.by_ref().take(MESSAGE_MAX_LINES).collect();
    if kept.is_empty() {
        return None;
    }
    if truncated || lines.next().is_some() {
        kept.push("...");
    }
    Some(kept.join("\n"))
}

fn build_overlay_lines(stdout: &[u8], stderr: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(stdout)
        .lines()
        .map(str::to_owned)
        .collect();

    let stderr_lines: Vec<String> = String::from_utf8_lossy(stderr)
        .lines()
        .map(str::to_owned)
        .collect();

    if !stderr_lines.is_empty() {
        if !lines.is_empty() {
            lines.push(String::new());
        }

        lines.extend(stderr_lines);
    }

    lines
}

/// Waits for the command and reports its result according to its mode.
fn wait_for(
    mut proc: Child,
    name: &str,
    mode: CommandMode,
    cancel: Option<(Receiver<()>, ActiveCommandGuard)>,
    res_tx: &Sender<WorkerResponse>,
) {
    let limit = match mode {
        CommandMode::Overlay { .. } => OVERLAY_MAX_BYTES,
        CommandMode::Background { .. } | CommandMode::Message => MESSAGE_KEEP_BYTES,
    };
    let stdout = proc.stdout.take().map(|s| PipeCapture::spawn(s, limit));
    let stderr = proc.stderr.take().map(|s| PipeCapture::spawn(s, limit));

    let cancel_rx = cancel.as_ref().map(|(rx, _guard)| rx);
    let Some(status) = wait_proc(&mut proc, cancel_rx) else {
        return;
    };

    if let CommandMode::Background { check_status } = mode
        && matches!(&status, Ok(s) if !check_status || s.success())
    {
        return;
    }

    let deadline = Instant::now() + STREAM_GRACE;
    let (stdout, stdout_trunc) = stdout.map(|p| p.finish(deadline)).unwrap_or_default();
    let (stderr, stderr_trunc) = stderr.map(|p| p.finish(deadline)).unwrap_or_default();
    let truncated = stdout_trunc || stderr_trunc;

    let response = match mode {
        CommandMode::Background { .. } => {
            let message = match status {
                Ok(status) => match first_non_empty_line(&stderr) {
                    Some(line) => format!("{name}: {status}: {line}"),
                    None => format!("{name}: {status}"),
                },
                Err(e) => format!("{name}: {e}"),
            };
            WorkerResponse::Error(message)
        }
        CommandMode::Message => match status {
            Ok(status) if status.success() => {
                let msg = match collect_message_lines(&stdout, &stderr, truncated) {
                    Some(text) if text.contains('\n') => format!("{name}:\n{text}"),
                    Some(line) => format!("{name}: {}", line.trim()),
                    None => format!("{name}: done"),
                };
                WorkerResponse::Message(msg)
            }
            Ok(status) => {
                let msg = match collect_message_lines(&stderr, &stdout, truncated) {
                    Some(text) if text.contains('\n') => format!("{name}: {status}\n{text}"),
                    Some(line) => format!("{name}: {status}: {}", line.trim()),
                    None => format!("{name}: {status}"),
                };
                WorkerResponse::Error(msg)
            }
            Err(e) => WorkerResponse::Error(format!("{name}: {e}")),
        },
        CommandMode::Overlay { id, tab_id } => {
            let (lines, success, exit_code) = match status {
                Ok(status) => (
                    build_overlay_lines(&stdout, &stderr),
                    status.success(),
                    status.code(),
                ),
                Err(e) => (vec![format!("{name}: {e}")], false, None),
            };
            WorkerResponse::CommandOutput {
                id,
                lines,
                success,
                exit_code,
                truncated,
                tab_id,
            }
        }
    };

    let _ = res_tx.send(response);
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;
    use std::time::Instant;

    use crossbeam_channel::unbounded;
    use tempfile::{TempDir, tempdir};

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn wait_for_file(path: &Path) {
        let deadline = Instant::now() + TIMEOUT;
        while !path.exists() {
            assert!(Instant::now() < deadline, "timed out waiting for {path:?}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    fn start_runner() -> (Sender<RunnerCommand>, Receiver<WorkerResponse>, TempDir) {
        let dir = tempdir().expect("temp dir is created");
        let (cmd_tx, cmd_rx) = unbounded();
        let (res_tx, res_rx) = unbounded();
        start(cmd_rx, res_tx);
        (cmd_tx, res_rx, dir)
    }

    fn make_task(program: &str, args: &[&str], dir: &Path, mode: CommandMode) -> CommandTask {
        CommandTask {
            program: PathBuf::from(program),
            args: args.iter().map(OsString::from).collect(),
            dir: Some(dir.to_path_buf()),
            mode,
        }
    }

    fn run_mode(
        program: &str,
        args: &[&str],
        mode: CommandMode,
    ) -> (Receiver<WorkerResponse>, TempDir) {
        let (cmd_tx, res_rx, dir) = start_runner();
        let task = make_task(program, args, dir.path(), mode);
        cmd_tx
            .send(RunnerCommand::Run(task))
            .expect("runner thread is running");
        (res_rx, dir)
    }

    fn run(
        program: &str,
        args: &[&str],
        check_status: bool,
    ) -> (Receiver<WorkerResponse>, TempDir) {
        run_mode(program, args, CommandMode::Background { check_status })
    }

    fn error_message(res_rx: &Receiver<WorkerResponse>) -> String {
        match res_rx.recv_timeout(TIMEOUT) {
            Ok(WorkerResponse::Error(message)) => message,
            other => panic!("expected an error, got {other:?}"),
        }
    }

    // Disconnected means every sender is gone without sending anything
    fn assert_nothing_sent(res_rx: &Receiver<WorkerResponse>) {
        assert_eq!(
            res_rx.recv_timeout(TIMEOUT).err(),
            Some(RecvTimeoutError::Disconnected)
        );
    }

    #[cfg(unix)]
    #[test]
    fn failure_reports_the_first_stderr_line() {
        let (res_rx, _dir) = run(
            "sh",
            &["-c", "echo first >&2; echo second >&2; exit 3"],
            true,
        );
        assert_eq!(error_message(&res_rx), "sh: exit status: 3: first");
    }

    #[cfg(windows)]
    #[test]
    fn failure_reports_the_first_stderr_line() {
        let (res_rx, _dir) = run(
            "cmd",
            &["/C", "echo first 1>&2 & echo second 1>&2 & exit /B 3"],
            true,
        );
        assert_eq!(error_message(&res_rx), "cmd: exit code: 3: first");
    }

    #[cfg(unix)]
    #[test]
    fn success_sends_nothing() {
        let (res_rx, _dir) = run("sh", &["-c", "echo ignored; exit 0"], true);
        assert_nothing_sent(&res_rx);
    }

    #[cfg(windows)]
    #[test]
    fn success_sends_nothing() {
        let (res_rx, _dir) = run("cmd", &["/C", "echo ignored & exit /B 0"], true);
        assert_nothing_sent(&res_rx);
    }

    #[cfg(unix)]
    #[test]
    fn unchecked_failure_sends_nothing() {
        let (res_rx, _dir) = run("sh", &["-c", "echo ignored >&2; exit 1"], false);
        assert_nothing_sent(&res_rx);
    }

    #[cfg(windows)]
    #[test]
    fn unchecked_failure_sends_nothing() {
        let (res_rx, _dir) = run("cmd", &["/C", "echo ignored 1>&2 & exit /B 1"], false);
        assert_nothing_sent(&res_rx);
    }

    #[cfg(unix)]
    #[test]
    fn chatty_stderr_does_not_kill_the_command() {
        let (res_rx, _dir) = run(
            "sh",
            &["-c", "yes runa | head -c 1000000 >&2 && exit 3"],
            true,
        );
        assert_eq!(error_message(&res_rx), "sh: exit status: 3: runa");
    }

    #[cfg(unix)]
    #[test]
    fn launcher_reports_while_spawned_proc_keeps_stderr_open() {
        let started = Instant::now();
        let (res_rx, _dir) = run("sh", &["-c", "echo started >&2; sleep 3 & exit 3"], true);
        match res_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(WorkerResponse::Error(msg)) => assert_eq!(msg, "sh: exit status: 3: started"),
            other => panic!("expected an error before the spawned proc exits, got {other:?}"),
        }
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[cfg(unix)]
    #[test]
    fn message_mode_reports_while_spawned_proc_keeps_stdout_open() {
        let (res_rx, _dir) = run_mode(
            "sh",
            &["-c", "echo pushed; sleep 3 &"],
            CommandMode::Message,
        );
        match res_rx.recv_timeout(Duration::from_secs(2)) {
            Ok(WorkerResponse::Message(msg)) => assert_eq!(msg, "sh: pushed"),
            other => panic!("expected message before the spawned proc exits, got {other:?}"),
        }
    }

    #[test]
    fn missing_program_reports_its_name() {
        let (res_rx, _dir) = run("runa-no-such-program", &[], false);
        assert!(error_message(&res_rx).starts_with("runa-no-such-program: "));
    }

    #[cfg(unix)]
    #[test]
    fn message_mode_reports_stdout_or_stderr() {
        let (res_rx, _dir) = run_mode("sh", &["-c", "echo pushed >&2"], CommandMode::Message);
        match res_rx.recv_timeout(TIMEOUT) {
            Ok(WorkerResponse::Message(msg)) => assert_eq!(msg, "sh: pushed"),
            other => panic!("expected message, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn message_mode_keeps_multiline_output_up_to_cap() {
        let (res_rx, _dir) = run_mode(
            "sh",
            &[
                "-c",
                "printf 'To remote\\n   abc..def  main -> main\\n' >&2",
            ],
            CommandMode::Message,
        );
        match res_rx.recv_timeout(TIMEOUT) {
            Ok(WorkerResponse::Message(msg)) => {
                assert_eq!(msg, "sh:\nTo remote\n   abc..def  main -> main");
            }
            other => panic!("expected message, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn overlay_mode_captures_stdout_and_stderr() {
        let (cmd_tx, res_rx, dir) = start_runner();
        let task = make_task(
            "sh",
            &["-c", "echo out; echo err >&2"],
            dir.path(),
            CommandMode::Overlay {
                id: 7,
                tab_id: Some(1),
            },
        );
        cmd_tx
            .send(RunnerCommand::Run(task))
            .expect("runner thread is running");

        match res_rx.recv_timeout(TIMEOUT) {
            Ok(WorkerResponse::CommandOutput {
                id,
                lines,
                success,
                exit_code,
                truncated,
                tab_id,
            }) => {
                assert_eq!(id, 7);
                assert_eq!(tab_id, Some(1));
                assert!(success);
                assert_eq!(exit_code, Some(0));
                assert!(!truncated);
                assert_eq!(lines, vec!["out", "", "err"]);
            }
            other => panic!("expected command output, got {other:?}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn overlay_mode_cancel_stops_running_command() {
        let (cmd_tx, res_rx, dir) = start_runner();
        let task = make_task(
            "sh",
            &["-c", "sleep 0.4 && echo survived"],
            dir.path(),
            CommandMode::Overlay {
                id: 42,
                tab_id: Some(0),
            },
        );
        cmd_tx
            .send(RunnerCommand::Run(task))
            .expect("runner thread is running");
        cmd_tx
            .send(RunnerCommand::Cancel(42))
            .expect("runner thread is running");

        assert_eq!(
            res_rx.recv_timeout(Duration::from_millis(600)).err(),
            Some(RecvTimeoutError::Timeout)
        );

        drop(cmd_tx);
        assert_nothing_sent(&res_rx);
    }

    #[cfg(unix)]
    #[test]
    fn overlay_mode_cancel_stops_descendants() {
        let (cmd_tx, res_rx, dir) = start_runner();
        let task = make_task(
            "sh",
            &[
                "-c",
                "sh -c 'touch ready && sleep 0.5 && touch leaked'; true",
            ],
            dir.path(),
            CommandMode::Overlay {
                id: 43,
                tab_id: Some(0),
            },
        );
        cmd_tx
            .send(RunnerCommand::Run(task))
            .expect("runner thread is running");

        wait_for_file(&dir.path().join("ready"));
        cmd_tx
            .send(RunnerCommand::Cancel(43))
            .expect("runner thread is running");

        drop(cmd_tx);
        assert_nothing_sent(&res_rx);

        thread::sleep(Duration::from_millis(700));
        assert!(
            !dir.path().join("leaked").exists(),
            "descendant process kept running after cancel"
        );
    }

    #[cfg(windows)]
    #[test]
    fn overlay_mode_cancel_stops_descendants() {
        let (cmd_tx, res_rx, dir) = start_runner();
        std::fs::write(
            dir.path().join("inner.cmd"),
            concat!(
                "@echo off\r\n",
                "echo ok > ready\r\n",
                "ping -n 3 127.0.0.1 > nul\r\n",
                "echo leaked > leaked\r\n",
            ),
        )
        .expect("script is created");

        let task = make_task(
            "cmd",
            &["/C", "cmd", "/C", ".\\inner.cmd"],
            dir.path(),
            CommandMode::Overlay {
                id: 43,
                tab_id: Some(0),
            },
        );
        cmd_tx
            .send(RunnerCommand::Run(task))
            .expect("runner thread is running");

        wait_for_file(&dir.path().join("ready"));
        cmd_tx
            .send(RunnerCommand::Cancel(43))
            .expect("runner thread is running");

        drop(cmd_tx);
        assert_nothing_sent(&res_rx);

        thread::sleep(Duration::from_millis(2500));
        assert!(
            !dir.path().join("leaked").exists(),
            "descendant process kept running after cancel"
        );
    }

    #[test]
    fn overlay_mode_missing_program_still_responds() {
        let (res_rx, _dir) = run_mode(
            "runa-no-such-program",
            &[],
            CommandMode::Overlay {
                id: 9,
                tab_id: None,
            },
        );
        match res_rx.recv_timeout(TIMEOUT) {
            Ok(WorkerResponse::CommandOutput {
                id,
                lines,
                success,
                exit_code,
                ..
            }) => {
                assert_eq!(id, 9);
                assert!(!success);
                assert_eq!(exit_code, None);
                assert!(lines[0].starts_with("runa-no-such-program: "));
            }
            other => panic!("expected command output, got {other:?}"),
        }
    }
}
