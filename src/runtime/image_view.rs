//! Terminal image overlay tracking
//!
//! Coordinates clearing, skipping and flushing native pixel previews around ratatui frames.

use std::io;

use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
    style::Color,
};

use crate::core::preview::{ImageArea, RenderedImage};

const CLEAR_TAINT_A: Color = Color::Indexed(1);
const CLEAR_TAINT_B: Color = Color::Indexed(2);

#[derive(Default)]
pub(super) struct ImageView {
    active: Option<RenderedImage>,
    pending_draw: Option<RenderedImage>,
    pending_clear: Option<Rect>,
    keep_cells: bool,
    clear_toggle: bool,
    invalidated: bool,
}

impl ImageView {
    pub(super) fn prepare(
        &mut self,
        desired: Option<&RenderedImage>,
        out: &mut impl io::Write,
    ) -> io::Result<()> {
        self.pending_draw = None;
        self.keep_cells = false;

        if let Some(current) = &self.active {
            if !self.invalidated
                && let Some(next) = desired
                && current.same_as(next)
            {
                self.keep_cells = true;
                return Ok(());
            }

            current.clear(out)?;
            self.record_clear(current.drawn_area());
            self.active = None;
        }

        self.invalidated = false;

        if let Some(next) = desired {
            self.pending_draw = Some(next.clone());
        }

        Ok(())
    }

    pub(super) fn sync_layout(&mut self, preview_area: Option<ImageArea>) {
        if let Some(pending) = &self.pending_draw
            && Some(pending.area()) != preview_area
        {
            self.pending_draw = None;
        }

        if self.keep_cells
            && let Some(active) = &self.active
            && Some(active.area()) != preview_area
        {
            self.keep_cells = false;
            self.invalidated = true;
        }
    }

    pub(super) fn after_render(&mut self, buf: &mut Buffer) {
        if let Some(area) = self.pending_clear.take() {
            self.clear_toggle = !self.clear_toggle;
            taint_blank_cells(buf, area, self.clear_toggle);
        } else if self.keep_cells
            && let Some(active) = &self.active
        {
            skip_image_cells(buf, to_rect(active.drawn_area()));
        }
    }

    pub(super) fn flush(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        if let Some(image) = self.pending_draw.take() {
            image.write(out)?;
            self.active = Some(image);
        }

        Ok(())
    }

    pub(super) fn clear(&mut self, out: &mut impl io::Write) -> io::Result<()> {
        self.pending_draw = None;
        self.keep_cells = false;
        self.invalidated = false;

        if let Some(current) = self.active.take() {
            current.clear(out)?;
            self.record_clear(current.drawn_area());
        }

        Ok(())
    }

    pub(super) fn invalidate(&mut self) {
        self.invalidated = true;
    }

    fn record_clear(&mut self, area: ImageArea) {
        let rect = to_rect(area);

        self.pending_clear = Some(match self.pending_clear {
            Some(prev) => prev.union(rect),
            None => rect,
        });
    }
}

const fn to_rect(area: ImageArea) -> Rect {
    Rect::new(area.x(), area.y(), area.cols(), area.rows())
}

fn skip_image_cells(buf: &mut Buffer, area: Rect) {
    let clipped = area.intersection(*buf.area());
    for y in clipped.top()..clipped.bottom() {
        for x in clipped.left()..clipped.right() {
            if let Some(cell) = buf.cell_mut((x, y)) {
                cell.set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

fn taint_blank_cells(buf: &mut Buffer, area: Rect, toggle: bool) {
    let (primary, fallback) = if toggle {
        (CLEAR_TAINT_A, CLEAR_TAINT_B)
    } else {
        (CLEAR_TAINT_B, CLEAR_TAINT_A)
    };

    let clipped = area.intersection(*buf.area());
    for y in clipped.top()..clipped.bottom() {
        for x in clipped.left()..clipped.right() {
            if let Some(cell) = buf.cell_mut((x, y))
                && cell.symbol() == " "
                && cell.modifier.is_empty()
            {
                let fg = if cell.fg == primary {
                    fallback
                } else {
                    primary
                };
                cell.set_fg(fg);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::style::{Modifier, Style};

    #[test]
    fn taint_skips_underlined_and_text_cells() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 4, 2));
        buf[(0, 0)].set_symbol("A").set_fg(Color::Blue);
        buf[(1, 0)].set_symbol(" ").set_style(
            Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::UNDERLINED),
        );
        buf[(2, 0)].set_symbol(" ").set_fg(CLEAR_TAINT_A);

        taint_blank_cells(&mut buf, Rect::new(0, 0, 4, 2), true);

        assert_eq!(buf[(0, 0)].fg, Color::Blue);
        assert_eq!(buf[(1, 0)].fg, Color::Yellow);
        assert_eq!(buf[(2, 0)].fg, CLEAR_TAINT_B);
        assert_eq!(buf[(3, 0)].fg, CLEAR_TAINT_A);
    }
}
