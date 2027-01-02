//! Preview worker thread module.
//!
//! This module holds the implementation of the preview worker thread.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use crossbeam_channel::{Receiver, Sender};

use crate::core::preview::{self, ImageProtocol, PreviewLines};
use crate::core::proc;
use crate::core::workers::{PreviewTask, WorkerResponse};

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
) {
    thread::spawn(move || {
        let protocol = proc::cfi_protocol().map(|name| ImageProtocol::from_name(&name));
        let mut cell_px = protocol.and_then(|_| query_cell_px());

        while let Ok(PreviewTask {
            path,
            max_lines,
            pane_width,
            tab_width,
            scroll,
            preview_mode,
            image_area,
            request_id,
            tab_id,
        }) = task_rx.recv()
        {
            if terminal_resized.swap(false, Ordering::Relaxed) && protocol.is_some() {
                cell_px = query_cell_px();
            }

            let (lines, is_eof) = if let Some(proto) = protocol
                && let Some(area) = image_area
                && let Some(image) = preview::load_image(&path, proto, cell_px, area)
            {
                (PreviewLines::Image(image), true)
            } else {
                preview::load(
                    &path,
                    &preview_mode,
                    max_lines,
                    pane_width,
                    tab_width,
                    scroll,
                )
            };

            let _ = res_tx.send(WorkerResponse::PreviewLoaded {
                path,
                lines,
                scroll,
                is_eof,
                request_id,
                tab_id,
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use crate::core::preview::{PreviewLines, PreviewMode};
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
