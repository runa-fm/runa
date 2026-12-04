//! Find feature worker thread.
//!
//! Runs fd searches on demand for the active Find dialog,

use std::io::{BufRead, BufReader};
use std::mem;
use std::path::PathBuf;
use std::process::{Child, ChildStdout};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, bounded, select};
use fuzzy_matcher::skim::SkimMatcherV2;

use crate::core::{
    FindResult,
    proc::{self, FindQuery, MatchScore},
    workers::{FindCommand, WorkerResponse},
};
use crate::utils::{path, text::StrBuffer};

const BUFREADER_SIZE: usize = 32 * 1024;
const MAX_MATCH_BYTES: usize = 512 * 1024;
const BATCH_ENTRIES: usize = 512;
const BATCH_CHANNEL_CAP: usize = 4;
const BATCH_FLUSH_INTERVAL: Duration = Duration::from_millis(25);
const STREAM_EMIT_INTERVAL: Duration = Duration::from_millis(40);
const MAX_DISPLAY_RESULTS: usize = 500;
const INITIAL_PATHS_CAP: usize = 256;
const INITIAL_BYTES_CAP: usize = 8 * 1024;

struct ScoredIdx {
    idx: u32,
    score: MatchScore,
}

enum ReaderMsg {
    Batch(StrBuffer),
    Truncated,
}

enum FinderEvent {
    Cmd(Option<FindCommand>),
    Reader(Option<ReaderMsg>),
}

struct FindSession {
    base_dir: PathBuf,
    max_results: usize,
    show_hidden: bool,
    max_match_bytes: usize,
    tab_id: Option<usize>,
    paths: StrBuffer,
    query: FindQuery,
    request_id: u64,
    matches: Vec<ScoredIdx>,
    scanning: bool,
    truncated: bool,
    dirty: bool,
    last_emit: Instant,
    proc: Option<Child>,
    batch_rx: Option<Receiver<ReaderMsg>>,
    stop: Arc<AtomicBool>,
}

impl FindSession {
    fn open(
        base_dir: PathBuf,
        max_results: usize,
        show_hidden: bool,
        tab_id: Option<usize>,
    ) -> Self {
        Self::open_with_limit(base_dir, max_results, show_hidden, tab_id, MAX_MATCH_BYTES)
    }

    fn open_with_limit(
        base_dir: PathBuf,
        max_results: usize,
        show_hidden: bool,
        tab_id: Option<usize>,
        max_match_bytes: usize,
    ) -> Self {
        Self {
            base_dir,
            max_results,
            show_hidden,
            max_match_bytes,
            tab_id,
            paths: StrBuffer::default(),
            query: FindQuery::new(""),
            request_id: 0,
            matches: Vec::new(),
            scanning: false,
            truncated: false,
            dirty: false,
            last_emit: Instant::now(),
            proc: None,
            batch_rx: None,
            stop: Arc::new(AtomicBool::new(false)),
        }
    }

    fn set_query(
        &mut self,
        matcher: &SkimMatcherV2,
        query: &str,
        request_id: u64,
        res_tx: &Sender<WorkerResponse>,
    ) {
        let next = FindQuery::new(query);
        self.request_id = request_id;

        if next.is_empty() {
            self.stop_proc();
            self.query = next;
            self.paths = StrBuffer::default();
            self.matches.clear();
            self.scanning = false;
            self.truncated = false;
            self.dirty = false;
            self.emit_results(res_tx);
            return;
        }

        if !self.scanning && !self.truncated && next.can_narrow_from(&self.query) {
            self.matches.retain_mut(|entry| {
                let rel = self.paths.get(entry.idx as usize);
                if let Some(score) = proc::score_path(matcher, rel, &next) {
                    entry.score = score;
                    true
                } else {
                    false
                }
            });
            self.query = next;
            self.dirty = false;
            self.emit_results(res_tx);
            return;
        }

        self.stop_proc();
        self.query = next;
        self.paths = StrBuffer::with_capacity(INITIAL_PATHS_CAP, INITIAL_BYTES_CAP);
        self.matches.clear();
        self.truncated = false;
        self.dirty = false;
        self.last_emit = Instant::now();

        let stop = Arc::new(AtomicBool::new(false));
        let (proc, batch_rx, scanning) = attach_fd(
            proc::spawn_fd_query(&self.base_dir, self.show_hidden, &self.query),
            self.max_match_bytes,
            &stop,
        );

        self.stop = stop;
        self.proc = proc;
        self.batch_rx = batch_rx;
        self.scanning = scanning;
        if !self.scanning {
            self.emit_results(res_tx);
        }
    }

    fn handle_truncated(&mut self, res_tx: &Sender<WorkerResponse>) {
        self.truncated = true;
        self.finish_scan(res_tx);
    }

    fn ingest_batch(
        &mut self,
        matcher: &SkimMatcherV2,
        batch: StrBuffer,
        res_tx: &Sender<WorkerResponse>,
    ) {
        let start_idx = self.paths.len();
        let mut hit_cap = false;

        for rel in batch.iter() {
            if self.paths.bytes_len().saturating_add(rel.len()) > self.max_match_bytes
                || !self.paths.push(rel)
            {
                hit_cap = true;
                break;
            }
        }

        if self.paths.len() > start_idx {
            let prev_len = self.matches.len();
            self.score_range(matcher, start_idx..self.paths.len());
            if self.matches.len() > prev_len {
                self.dirty = true;
            }
        }

        if hit_cap {
            self.handle_truncated(res_tx);
            return;
        }

        if self.dirty && self.last_emit.elapsed() >= STREAM_EMIT_INTERVAL {
            self.dirty = false;
            self.last_emit = Instant::now();
            self.emit_results(res_tx);
        }
    }

    fn finish_scan(&mut self, res_tx: &Sender<WorkerResponse>) {
        self.stop_proc();
        self.scanning = false;
        self.dirty = false;
        self.emit_results(res_tx);
    }

    fn score_range(&mut self, matcher: &SkimMatcherV2, range: std::ops::Range<usize>) {
        for idx in range {
            let rel = self.paths.get(idx);
            if let Some(score) = proc::score_path(matcher, rel, &self.query)
                && let Ok(idx) = u32::try_from(idx)
            {
                self.matches.push(ScoredIdx { idx, score });
            }
        }
    }

    fn emit_results(&mut self, res_tx: &Sender<WorkerResponse>) {
        let total_matches = self.matches.len();
        let limit = self.max_results.min(MAX_DISPLAY_RESULTS).min(total_matches);

        let results = if limit == 0 {
            Vec::new()
        } else {
            let paths = &self.paths;
            let cmp = |a: &ScoredIdx, b: &ScoredIdx| {
                let pa = paths.get(a.idx as usize);
                let pb = paths.get(b.idx as usize);
                b.score
                    .tier
                    .cmp(&a.score.tier)
                    .then_with(|| b.score.score.cmp(&a.score.score))
                    .then_with(|| a.score.depth.cmp(&b.score.depth))
                    .then_with(|| pa.len().cmp(&pb.len()))
                    .then_with(|| pa.cmp(pb))
            };

            if total_matches > limit {
                self.matches.select_nth_unstable_by(limit - 1, cmp);
                self.matches[..limit].sort_unstable_by(cmp);
            } else {
                self.matches.sort_unstable_by(cmp);
            }

            self.matches[..limit]
                .iter()
                .map(|m| FindResult::new(paths.get(m.idx as usize).to_owned()))
                .collect()
        };

        let _ = res_tx.send(WorkerResponse::FindResults {
            base_dir: self.base_dir.clone(),
            results,
            total_matches,
            scanning: self.scanning,
            request_id: self.request_id,
            tab_id: self.tab_id,
        });
    }

    fn stop_proc(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.batch_rx = None;
        if let Some(mut proc) = self.proc.take() {
            let _ = proc.kill();
            let _ = proc.wait();
        }
    }
}

impl Drop for FindSession {
    fn drop(&mut self) {
        self.stop_proc();
    }
}

fn attach_fd(
    spawned: std::io::Result<Child>,
    max_match_bytes: usize,
    stop: &Arc<AtomicBool>,
) -> (Option<Child>, Option<Receiver<ReaderMsg>>, bool) {
    match spawned {
        Ok(mut proc) => {
            if let Some(stdout) = proc.stdout.take() {
                let (tx, rx) = bounded(BATCH_CHANNEL_CAP);
                spawn_reader(stdout, tx, Arc::clone(stop), max_match_bytes);
                (Some(proc), Some(rx), true)
            } else {
                let _ = proc.kill();
                let _ = proc.wait();
                (None, None, false)
            }
        }
        Err(_) => (None, None, false),
    }
}

fn spawn_reader(
    stdout: ChildStdout,
    batch_tx: Sender<ReaderMsg>,
    stop: Arc<AtomicBool>,
    max_match_bytes: usize,
) {
    thread::spawn(move || {
        let mut reader = BufReader::with_capacity(BUFREADER_SIZE, stdout);
        let mut raw = Vec::with_capacity(256);
        let mut batch = StrBuffer::with_capacity(BATCH_ENTRIES, BATCH_ENTRIES * 32);
        let mut total_bytes: usize = 0;
        let mut last_flush = Instant::now();
        let mut truncated = false;

        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }

            raw.clear();
            let Ok(read) = reader.read_until(b'\0', &mut raw) else {
                break;
            };
            if read == 0 {
                break;
            }

            if raw.last() == Some(&b'\0') {
                raw.pop();
            }
            if raw.is_empty() {
                continue;
            }

            let entry = String::from_utf8_lossy(&raw);
            let norm = path::normalize_separators(&entry);
            total_bytes = total_bytes.saturating_add(norm.len());
            if total_bytes > max_match_bytes {
                truncated = true;
                break;
            }

            let _ = batch.push(&norm);

            if batch.len() >= BATCH_ENTRIES || last_flush.elapsed() >= BATCH_FLUSH_INTERVAL {
                let to_send = mem::replace(
                    &mut batch,
                    StrBuffer::with_capacity(BATCH_ENTRIES, BATCH_ENTRIES * 32),
                );
                if batch_tx.send(ReaderMsg::Batch(to_send)).is_err() {
                    break;
                }
                last_flush = Instant::now();
            }
        }

        if batch.len() > 0 && batch_tx.send(ReaderMsg::Batch(batch)).is_err() {
            return;
        }
        if truncated {
            let _ = batch_tx.send(ReaderMsg::Truncated);
        }
    });
}

pub(super) fn start(cmd_rx: Receiver<FindCommand>, res_tx: Sender<WorkerResponse>) {
    thread::spawn(move || {
        let matcher = SkimMatcherV2::default();
        let mut session: Option<FindSession> = None;
        let mut pending_cmd: Option<FindCommand> = None;

        loop {
            let event = if let Some(cmd) = pending_cmd.take() {
                FinderEvent::Cmd(Some(cmd))
            } else if let Ok(cmd) = cmd_rx.try_recv() {
                FinderEvent::Cmd(Some(cmd))
            } else if let Some(batch_rx) = session.as_ref().and_then(|s| s.batch_rx.as_ref()) {
                select! {
                    recv(cmd_rx) -> msg => FinderEvent::Cmd(msg.ok()),
                    recv(batch_rx) -> msg => FinderEvent::Reader(msg.ok()),
                }
            } else {
                FinderEvent::Cmd(cmd_rx.recv().ok())
            };

            match event {
                FinderEvent::Cmd(None) => break,
                FinderEvent::Cmd(Some(FindCommand::Open {
                    base_dir,
                    max_results,
                    show_hidden,
                    tab_id,
                })) => {
                    drop(session.take());
                    session = Some(FindSession::open(
                        base_dir,
                        max_results,
                        show_hidden,
                        tab_id,
                    ));
                }
                FinderEvent::Cmd(Some(FindCommand::Query {
                    mut query,
                    mut request_id,
                })) => {
                    while let Ok(next) = cmd_rx.try_recv() {
                        match next {
                            FindCommand::Query {
                                query: next_query,
                                request_id: next_id,
                            } => {
                                query = next_query;
                                request_id = next_id;
                            }
                            other => {
                                pending_cmd = Some(other);
                                break;
                            }
                        }
                    }

                    if let Some(active) = session.as_mut() {
                        active.set_query(&matcher, &query, request_id, &res_tx);
                    }
                }
                FinderEvent::Cmd(Some(FindCommand::Close)) => {
                    session = None;
                }
                FinderEvent::Reader(Some(ReaderMsg::Batch(batch))) => {
                    if let Some(active) = session.as_mut() {
                        active.ingest_batch(&matcher, batch, &res_tx);
                    }
                }
                FinderEvent::Reader(Some(ReaderMsg::Truncated)) => {
                    if let Some(active) = session.as_mut() {
                        active.handle_truncated(&res_tx);
                    }
                }
                FinderEvent::Reader(None) => {
                    if let Some(active) = session.as_mut() {
                        active.finish_scan(&res_tx);
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::workers::test_support::{TEST_TAB_ID, TEST_TIMEOUT, fd_available};
    use crate::core::workers::{FindCommand, WorkerResponse, Workers};

    use std::collections::HashSet;
    use std::fs::{self, File};
    use std::time::Instant;
    use tempfile::tempdir;

    #[test]
    fn worker_find_session_streams_ranks_and_narrows() -> Result<(), Box<dyn std::error::Error>> {
        if !fd_available() {
            return Ok(());
        }

        let dir = tempdir()?;
        for i in 0..5 {
            File::create(dir.path().join(format!("crab_{i}.txt")))?;
        }
        let nested = dir.path().join("deep").join("crab_dir");
        fs::create_dir_all(&nested)?;
        File::create(nested.join("other.txt"))?;
        File::create(dir.path().join("crab.txt"))?;

        let workers = Workers::spawn();
        let res_rx = workers.response_rx();

        workers.send_find(FindCommand::Open {
            base_dir: dir.path().to_path_buf(),
            max_results: 20,
            show_hidden: false,
            tab_id: TEST_TAB_ID,
        });
        workers.send_find(FindCommand::Query {
            query: "crab".to_string(),
            request_id: 1,
        });

        let deadline = Instant::now() + TEST_TIMEOUT;
        let expected_files: HashSet<&str> = [
            "crab.txt",
            "crab_0.txt",
            "crab_1.txt",
            "crab_2.txt",
            "crab_3.txt",
            "crab_4.txt",
        ]
        .into_iter()
        .collect();

        let mut final_results = None;
        while Instant::now() < deadline {
            match res_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(WorkerResponse::FindResults {
                    results,
                    scanning: false,
                    request_id: 1,
                    ..
                }) => {
                    final_results = Some(results);
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }

        let results = final_results.expect("Did not receive final FindResults response in time");
        let found: HashSet<&str> = results.iter().map(|r| r.relative()).collect();
        for expected in &expected_files {
            assert!(
                found.contains(expected),
                "Expected {expected:?} in results: {found:?}"
            );
        }

        workers.send_find(FindCommand::Query {
            query: "crab.txt".to_string(),
            request_id: 2,
        });

        let mut narrowed = None;
        while Instant::now() < deadline {
            match res_rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(WorkerResponse::FindResults {
                    results,
                    request_id: 2,
                    ..
                }) => {
                    narrowed = Some(results);
                    break;
                }
                Ok(_) => continue,
                Err(_) => break,
            }
        }

        let narrowed = narrowed.expect("Did not receive narrowed FindResults response in time");
        assert_eq!(narrowed.first().map(|r| r.relative()), Some("crab.txt"));

        workers.send_find(FindCommand::Close);
        Ok(())
    }

    #[test]
    fn broad_query_truncation_recovers_on_more_specific_query()
    -> Result<(), Box<dyn std::error::Error>> {
        if !fd_available() {
            return Ok(());
        }

        let dir = tempdir()?;
        for i in 0..20 {
            File::create(dir.path().join(format!("filler_file_name_{i:02}.txt")))?;
        }
        let target_dir = dir.path().join("deep").join("config");
        fs::create_dir_all(&target_dir)?;
        File::create(target_dir.join("runa.toml"))?;

        let (res_tx, res_rx) = crossbeam_channel::unbounded();
        let matcher = SkimMatcherV2::default();
        let mut session =
            FindSession::open_with_limit(dir.path().to_path_buf(), 20, false, TEST_TAB_ID, 64);

        session.set_query(&matcher, "f", 1, &res_tx);
        while let Some(rx) = session.batch_rx.clone() {
            match rx.recv_timeout(TEST_TIMEOUT) {
                Ok(ReaderMsg::Batch(batch)) => session.ingest_batch(&matcher, batch, &res_tx),
                Ok(ReaderMsg::Truncated) => session.handle_truncated(&res_tx),
                Err(_) => session.finish_scan(&res_tx),
            }
        }
        assert!(session.truncated);

        session.set_query(&matcher, "runa.toml", 2, &res_tx);
        while let Some(rx) = session.batch_rx.clone() {
            match rx.recv_timeout(TEST_TIMEOUT) {
                Ok(ReaderMsg::Batch(batch)) => session.ingest_batch(&matcher, batch, &res_tx),
                Ok(ReaderMsg::Truncated) => session.handle_truncated(&res_tx),
                Err(_) => session.finish_scan(&res_tx),
            }
        }

        let mut final_results = Vec::new();
        while let Ok(msg) = res_rx.try_recv() {
            if let WorkerResponse::FindResults {
                results,
                scanning: false,
                request_id: 2,
                ..
            } = msg
            {
                final_results = results;
            }
        }

        assert_eq!(
            final_results.first().map(|r| r.relative()),
            Some("deep/config/runa.toml")
        );
        Ok(())
    }
}
