//! Runtime root for runa.
//!
//! Holds the app states, the shared clipboard and the workers and drives them for the event
//! loop.
//! This Module is the main orchestration of runa, that ties everything together.
//!
//! [RunaRoot] is the main struct, which holds the [AppContainer], the [Clipboard] and the [Workers].

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crossterm::{
    cursor::Hide,
    event::KeyEvent,
    execute,
    terminal::{EnterAlternateScreen, LeaveAlternateScreen},
};
use ratatui::Frame;

use crate::app::tab;
use crate::app::{AppContainer, Clipboard, KeypressResult};
use crate::config::Config;
use crate::core::workers::{WorkerResponse, Workers};
use crate::runtime::image_view::ImageView;
use crate::ui;
use crate::utils::timings::{self, Throttler};

/// The main struct of runa
/// Contains the AppContainer, the shared clipboard and the worker pool
pub(crate) struct RunaRoot {
    container: AppContainer,
    clipboard: Clipboard,
    workers: Workers,
    image_view: ImageView,
    ui_reload_throttler: Throttler,
    config_reload_throttler: Throttler,
    watched_dirs: [Option<PathBuf>; 3],
}

impl RunaRoot {
    #[inline]
    pub(super) fn new(container: AppContainer, workers: Workers) -> Self {
        Self {
            container,
            clipboard: Clipboard::default(),
            workers,
            image_view: ImageView::default(),
            config_reload_throttler: Throttler::default(),
            ui_reload_throttler: Throttler::default(),
            watched_dirs: Default::default(),
        }
    }

    pub(super) fn tick(&mut self) -> bool {
        let mut changed = self.update();
        changed |= self.container.current_mut().process_timers(&self.workers);

        if changed {
            self.sync_watch();

            if let AppContainer::Tabs(tabs) = &mut self.container {
                tabs.sync_tab_line();
            }
        }

        changed
    }

    pub(super) fn handle_keypress(&mut self, key: KeyEvent) -> KeypressResult {
        let result =
            self.container
                .current_mut()
                .handle_keypress(key, &self.workers, &mut self.clipboard);

        let result = match result {
            KeypressResult::Tab(tab_act) => {
                tab::handle_tab_action(&self.workers, &mut self.container, tab_act)
            }
            KeypressResult::Sort(config) => {
                tab::handle_sort_action(&mut self.container, config);
                KeypressResult::Consumed
            }
            other => other,
        };

        self.sync_watch();
        result
    }

    pub(super) fn render(&mut self, frame: &mut Frame) {
        let app = self.container.current_mut();
        let layout = ui::frame_layout(frame.area(), app);
        app.update_layout_metrics(&self.workers, layout.metrics());
        self.image_view.sync_layout(app.preview_area());
        ui::render(
            frame,
            app,
            &layout,
            &self.clipboard,
            self.workers.fileop_counts(),
        );
        self.image_view.after_render(frame.buffer_mut());
    }

    pub(super) fn reload_ui(&mut self, writer: &mut impl io::Write) -> io::Result<bool> {
        if !self
            .ui_reload_throttler
            .can_trigger(timings::throttle::UI_RELOAD)
        {
            return Ok(false);
        }

        self.ui_reload_throttler.touch();
        self.image_view.clear(writer)?;
        execute!(writer, LeaveAlternateScreen, EnterAlternateScreen, Hide,)?;
        self.container
            .current_mut()
            .push_overlay_message("UI reloaded!", timings::message::SHORT);

        Ok(true)
    }

    pub(super) fn prepare_image(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        let desired = self.container.current().preview_image();
        self.image_view.prepare(desired, out)
    }

    pub(super) fn flush_image(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.image_view.flush(out)
    }

    pub(super) fn clear_image(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.image_view.clear(out)
    }

    pub(super) fn handle_resize(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.workers.mark_terminal_resized();
        self.image_view.clear(out)
    }

    fn update(&mut self) -> bool {
        let mut changed = false;

        while let Ok(response) = self.workers.response_rx().try_recv() {
            changed = true;
            if matches!(response, WorkerResponse::ConfigChanged) {
                self.reload_config();
                continue;
            }

            self.container
                .route_worker_response(response, &self.workers);
        }
        changed
    }

    fn sync_watch(&mut self) {
        let shown = self.container.current().shown_dirs();
        if shown
            .iter()
            .zip(&self.watched_dirs)
            .all(|(now, last)| *now == last.as_deref())
        {
            return;
        }

        let cache = self.workers.cache();
        for last in self.watched_dirs.iter().flatten() {
            if !shown.contains(&Some(last.as_path())) {
                cache.invalidate_path(last);
            }
        }

        self.watched_dirs = shown.map(|dir| dir.map(Path::to_path_buf));
        self.workers
            .retarget_watch(self.watched_dirs.iter().flatten().cloned().collect());
    }

    fn reload_config(&mut self) {
        if !self
            .config_reload_throttler
            .can_trigger(timings::throttle::CONFIG_RELOAD)
        {
            return;
        }

        match Config::load() {
            Ok(config) => {
                self.config_reload_throttler.touch();
                self.image_view.invalidate();
                let new_config = Arc::new(config);

                match &mut self.container {
                    AppContainer::Single(app) => {
                        app.apply_new_config(Arc::clone(&new_config));
                        app.push_overlay_message(
                            "Configuration reloaded!",
                            timings::message::SHORT,
                        );
                    }
                    AppContainer::Tabs(tabs) => {
                        for tab in tabs.iter_mut() {
                            tab.apply_new_config(Arc::clone(&new_config));
                        }
                        tabs.sync_tab_line();
                        tabs.current_tab_mut().push_overlay_message(
                            "Configuration reloaded!",
                            timings::message::SHORT,
                        );
                    }
                }
            }
            Err(e) => {
                self.config_reload_throttler.touch();
                self.container
                    .current_mut()
                    .push_overlay_message(e, timings::message::LONG);
            }
        }
    }
}
