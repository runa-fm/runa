//! Image preview loading and protocol types.
//!
//! Calls cfi via core::proc to encode image files into terminal escape sequences and tracks the
//! cell area and the Kitty image IDs used to draw and clear them.

use std::ffi::OsStr;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Maximum source image file that can be previewed. (50 mb)
const MAX_IMAGE_BYTES: u64 = 50 * 1024 * 1024;

/// Maximum escape bytes read back from cfi. (4 mb)
pub(crate) const MAX_IMAGE_OUTPUT_BYTES: usize = 4 * 1024 * 1024;

/// Image file extensions supported by the image previewer.
const IMAGE_EXTS: &[&str] = &["png", "jpg", "jpeg", "webp", "gif", "bmp", "ico"];

// Protocols supported by cfi
const KITTY_PROTOCOL_NAME: &str = "kitty";
const SIXEL_PROTOCOL_NAME: &str = "sixel";
const ITERM2_PROTOCOL_NAME: &str = "iterm2";

/// Kitty protocol constants for image clearing.
const KITTY_DELETE_PLACEMENT: &str = "\x1b_Ga=d,d=i,q=2,i=";
const KITTY_DELETE_DATA: &str = "\x1b_Ga=d,d=I,q=2,i=";
const KITTY_APC_END: &str = "\x1b\\";

static NEXT_KITTY_ID: AtomicU32 = AtomicU32::new(1);

fn next_kitty_id() -> u32 {
    loop {
        let id = NEXT_KITTY_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageProtocol {
    Kitty,
    Sixel,
    Iterm2,
}

impl ImageProtocol {
    pub(crate) fn from_name(name: &str) -> Option<Self> {
        if name.eq_ignore_ascii_case(KITTY_PROTOCOL_NAME) {
            Some(Self::Kitty)
        } else if name.eq_ignore_ascii_case(SIXEL_PROTOCOL_NAME) {
            Some(Self::Sixel)
        } else if name.eq_ignore_ascii_case(ITERM2_PROTOCOL_NAME) {
            Some(Self::Iterm2)
        } else {
            None
        }
    }

    pub(crate) const fn cfi_arg(self) -> &'static str {
        match self {
            Self::Kitty => KITTY_PROTOCOL_NAME,
            Self::Sixel => SIXEL_PROTOCOL_NAME,
            Self::Iterm2 => ITERM2_PROTOCOL_NAME,
        }
    }

    pub(crate) fn next_id(self) -> Option<u32> {
        (self == Self::Kitty).then(next_kitty_id)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ImageMode {
    Auto,
    Force(ImageProtocol),
    Disabled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ImageArea {
    x: u16,
    y: u16,
    cols: u16,
    rows: u16,
}

impl ImageArea {
    pub(crate) const fn new(x: u16, y: u16, cols: u16, rows: u16) -> Self {
        Self { x, y, cols, rows }
    }

    crate::getters! {
        x: u16,
        y: u16,
        cols: u16,
        rows: u16,
    }

    pub(crate) const fn is_empty(self) -> bool {
        self.cols == 0 || self.rows == 0
    }

    pub(crate) fn to_arg(self) -> String {
        format!("{},{},{},{}", self.x, self.y, self.cols, self.rows)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct RenderedImage {
    bytes: Arc<[u8]>,
    area: ImageArea,
    kitty_id: Option<u32>,
}

impl RenderedImage {
    pub(crate) fn new(bytes: Vec<u8>, area: ImageArea, kitty_id: Option<u32>) -> Self {
        Self {
            bytes: Arc::from(bytes),
            area,
            kitty_id,
        }
    }

    crate::getters! {
        area: ImageArea,
    }

    pub(crate) fn same_as(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.bytes, &other.bytes) && self.area == other.area
    }

    /// Writes the encoded image escape sequence to out.
    pub(crate) fn write(&self, out: &mut impl io::Write) -> io::Result<()> {
        out.write_all(&self.bytes)?;
        out.flush()
    }

    pub(crate) fn clear(&self, out: &mut impl io::Write) -> io::Result<()> {
        if let Some(id) = self.kitty_id {
            write!(
                out,
                "{KITTY_DELETE_PLACEMENT}{id}{KITTY_APC_END}{KITTY_DELETE_DATA}{id}{KITTY_APC_END}"
            )?;
            out.flush()?;
        }

        Ok(())
    }
}

pub(crate) fn is_image_path(path: &Path) -> bool {
    path.extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| IMAGE_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

pub(crate) fn can_load_image(path: &Path, area: ImageArea) -> bool {
    if area.is_empty() || !is_image_path(path) {
        return false;
    }

    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= MAX_IMAGE_BYTES)
}
