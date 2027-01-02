//! Task definitions for the worker threads.
//!
//! Defines all the tasks that can be sent to the worker threads for processing.
//! Each task is represented by a struct that contains the necessary information for the worker to perform the task.

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use crate::core::FileEntry;
use crate::core::listing::{DirListOptions, SortConfig};
use crate::core::metadata::MetadataNeeds;
use crate::core::preview::{ImageArea, ImageMode, PreviewMode};

/// Represents a request to load a directory, either for navigation, parent directory, or preview.
/// Holds the request type and an associated request ID for tracking.
#[derive(Debug, Clone, Copy)]
pub(crate) enum DirRequest {
    Nav(u64),
    Parent(u64),
    Preview(u64),
}

pub(crate) struct LoadDirTask {
    pub(crate) path: PathBuf,
    pub(crate) focus: Option<OsString>,
    pub(crate) list: DirListOptions,
    pub(crate) sort_config: SortConfig,
    pub(crate) sort_date_format: Arc<str>,
    pub(crate) always_show: Arc<HashSet<OsString>>,
    pub(crate) request: DirRequest,
    pub(crate) tab_id: Option<usize>,
}

pub(crate) struct SortDirTask {
    pub(crate) path: PathBuf,
    pub(crate) entries: Arc<[FileEntry]>,
    pub(crate) focus: Option<OsString>,
    pub(crate) list: DirListOptions,
    pub(crate) sort_config: SortConfig,
    pub(crate) sort_date_format: Arc<str>,
    pub(crate) always_show: Arc<HashSet<OsString>>,
    pub(crate) request: DirRequest,
    pub(crate) tab_id: Option<usize>,
    pub(crate) read_at: Option<Instant>,
}

pub(crate) struct PreviewTask {
    pub(crate) path: PathBuf,
    pub(crate) max_lines: usize,
    pub(crate) pane_width: usize,
    pub(crate) tab_width: usize,
    pub(crate) scroll: usize,
    pub(crate) preview_mode: PreviewMode,
    pub(crate) image_mode: ImageMode,
    pub(crate) image_area: Option<ImageArea>,
    pub(crate) request_id: u64,
    pub(crate) tab_id: Option<usize>,
}

pub(crate) struct MetadataTask {
    pub(crate) path: PathBuf,
    pub(crate) date_format: String,
    pub(crate) needs: MetadataNeeds,
    pub(crate) request_id: u64,
    pub(crate) tab_id: Option<usize>,
}

pub(crate) enum FindCommand {
    Open {
        base_dir: PathBuf,
        max_results: usize,
        show_hidden: bool,
        tab_id: Option<usize>,
    },
    Query {
        query: String,
        request_id: u64,
    },
    Close,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum CommandMode {
    Background { check_status: bool },
    Message,
    Overlay { id: u64, tab_id: Option<usize> },
}

pub(crate) struct CommandTask {
    pub(crate) program: PathBuf,
    pub(crate) args: Vec<OsString>,
    pub(crate) dir: Option<PathBuf>,
    pub(crate) mode: CommandMode,
}

pub(crate) enum RunnerCommand {
    Run(CommandTask),
    Cancel(u64),
}

#[derive(Debug, Clone)]
pub(crate) struct TrashEntry {
    pub(crate) item: trash::TrashItem,
    pub(crate) size: Option<trash::TrashItemSize>,
    pub(crate) name_str: String,
}

impl TrashEntry {
    #[inline]
    pub(crate) fn is_dir(&self) -> bool {
        matches!(self.size, Some(trash::TrashItemSize::Entries(_)))
    }
}

pub(crate) enum TrashOperation {
    List,
    Restore(Vec<trash::TrashItem>),
    Purge(Arc<[trash::TrashItem]>),
    Empty(Arc<[trash::TrashItem]>),
}

/// Supported file system operations the worker can perform.
pub(crate) enum FileOperation {
    Delete(Arc<[PathBuf]>, bool),
    Rename {
        old: PathBuf,
        new: PathBuf,
        overwrite: bool,
    },
    Copy {
        src: Vec<PathBuf>,
        dest: PathBuf,
        cut: bool,
        focus: Option<OsString>,
    },
    Create {
        path: PathBuf,
        is_dir: bool,
        overwrite: bool,
    },
    Trash {
        op: TrashOperation,
        tab_id: Option<usize>,
    },
}
