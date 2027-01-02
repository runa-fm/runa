//! Preview worker thread module.
//!
//! This module holds the implementation of the preview worker thread.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crossbeam_channel::{Receiver, Sender};

use crate::core::preview::{
    self, ImageArea, ImageMode, ImageProtocol, PreviewLines, RenderedImage,
};
use crate::core::proc;
use crate::core::workers::{PreviewTask, WorkerResponse};
use crate::utils::timings;

enum CfiResult {
    Loaded(RenderedImage),
    Fallback,
    Superseded(PreviewTask),
    Closed,
}

fn query_cell_px() -> Option<(u16, u16)> {
    let ws = crossterm::terminal::window_size().ok()?;
    if ws.columns == 0 || ws.rows == 0 || ws.width == 0 || ws.height == 0 {
        return None;
    }
    Some(((ws.width / ws.columns).max(1), (ws.height / ws.rows).max(1)))
}

pub(super) fn start(
    task_rx: Receiver<PreviewTask>,
    res_tx: Sender<WorkerResponse>,
    terminal_resized: Arc<AtomicBool>,
    supports_images: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let detected = proc::cfi_protocol().and_then(|name| ImageProtocol::from_name(&name));
        supports_images.store(detected.is_some(), Ordering::Relaxed);

        let mut cell_px_queried = detected.is_some();
        let mut cell_px = detected.and_then(|_| query_cell_px());

        let mut next_task = task_rx.recv().ok();
        while let Some(PreviewTask {
            path,
            max_lines,
            pane_width,
            tab_width,
            scroll,
            preview_mode,
            image_mode,
            image_area,
            request_id,
            tab_id,
        }) = next_task
        {
            let active_proto = match image_mode {
                ImageMode::Disabled => None,
                ImageMode::Auto => detected.map(|proto| (proto, None)),
                ImageMode::Force(proto) => Some((proto, Some(proto.cfi_arg()))),
            };

            if terminal_resized.swap(false, Ordering::Relaxed) {
                cell_px_queried = false;
            }

            if active_proto.is_some() && !cell_px_queried {
                cell_px = query_cell_px();
                cell_px_queried = true;
            }

            let image = if let Some((proto, forced_proto)) = active_proto
                && let Some(area) = image_area
            {
                match run_cfi(&path, proto, forced_proto, cell_px, area, &task_rx) {
                    CfiResult::Loaded(image) => Some(image),
                    CfiResult::Fallback => None,
                    CfiResult::Superseded(mut newer) => {
                        while let Ok(latest) = task_rx.try_recv() {
                            newer = latest;
                        }
                        next_task = Some(newer);
                        continue;
                    }
                    CfiResult::Closed => break,
                }
            } else {
                None
            };

            let (lines, is_eof) = match image {
                Some(image) => (PreviewLines::Image(image), true),
                None => preview::load(
                    &path,
                    &preview_mode,
                    max_lines,
                    pane_width,
                    tab_width,
                    scroll,
                ),
            };

            let _ = res_tx.send(WorkerResponse::PreviewLoaded {
                path,
                lines,
                scroll,
                is_eof,
                request_id,
                tab_id,
            });
            next_task = task_rx.recv().ok();
        }
    });
}

fn run_cfi(
    path: &Path,
    protocol: ImageProtocol,
    forced_proto: Option<&str>,
    cell_px: Option<(u16, u16)>,
    area: ImageArea,
    task_rx: &Receiver<PreviewTask>,
) -> CfiResult {
    if !preview::can_load_image(path, area) {
        return CfiResult::Fallback;
    }

    let kitty_id = protocol.next_id();
    let area_arg = area.to_arg();
    let Ok(mut proc) = proc::spawn_cfi(path, &area_arg, cell_px, kitty_id, forced_proto) else {
        return CfiResult::Fallback;
    };
    let Some(stdout) = proc.stdout.take() else {
        proc::kill_process_tree(&mut proc);
        return CfiResult::Fallback;
    };

    let limit = (preview::MAX_IMAGE_OUTPUT_BYTES as u64).saturating_add(1);
    let (done_tx, done_rx) = crossbeam_channel::bounded(1);
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.take(limit).read_to_end(&mut bytes);
        let _ = done_tx.send(bytes);
    });

    crossbeam_channel::select! {
        recv(done_rx) -> res => {
            let Ok(bytes) = res else {
                proc::kill_process_tree(&mut proc);
                return CfiResult::Fallback;
            };
            if bytes.len() > preview::MAX_IMAGE_OUTPUT_BYTES {
                proc::kill_process_tree(&mut proc);
                return CfiResult::Fallback;
            }
            match proc.wait() {
                Ok(status) if status.success() && !bytes.is_empty() => {
                    CfiResult::Loaded(RenderedImage::new(bytes, area, kitty_id))
                }
                _ => CfiResult::Fallback,
            }
        }
        recv(task_rx) -> next => {
            proc::kill_process_tree(&mut proc);
            match next {
                Ok(task) => CfiResult::Superseded(task),
                Err(_) => CfiResult::Closed,
            }
        }
        default(timings::delay::PREVIEW_COMMAND_TIMEOUT) => {
            proc::kill_process_tree(&mut proc);
            CfiResult::Fallback
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::core::preview::{ImageMode, PreviewLines, PreviewMode};
    use crate::core::workers::test_support::{TEST_TAB_ID, TEST_TIMEOUT};
    use crate::core::workers::{PreviewTask, WorkerResponse, Workers};

    #[test]
    fn preview_worker_internal() -> Result<(), Box<dyn std::error::Error>> {
        let temp = tempfile::tempdir()?;
        let preview_file = temp.path().join("preview.txt");
        std::fs::write(&preview_file, "A\nB\nC\nD\n")?;
        let workers = Workers::spawn();
        workers.send_preview_file(PreviewTask {
            path: preview_file.clone(),
            max_lines: 2,
            pane_width: 40,
            tab_width: 4,
            scroll: 0,
            preview_mode: PreviewMode::Internal,
            image_mode: ImageMode::Auto,
            image_area: None,
            request_id: 3,
            tab_id: TEST_TAB_ID,
        });

        match workers.response_rx().recv_timeout(TEST_TIMEOUT)? {
            WorkerResponse::PreviewLoaded {
                lines: PreviewLines::Text(lines),
                ..
            } => {
                let previewed: Vec<_> = lines.iter().take(2).map(|s| s.trim_end()).collect();
                if previewed != vec!["A", "B"] {
                    return Err(format!("Preview did not match expected, got {:?}", lines).into());
                }
            }
            r => return Err(format!("Unexpected response: {:?}", r).into()),
        }
        Ok(())
    }
}
