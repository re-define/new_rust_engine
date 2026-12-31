//! Immediate-mode HUD in output pixels. CPU producers append in painter order.
//! The renderer consumes the immutable primitives and their sparse tile index.

mod batch;
mod diagnostics;
mod font;

pub use batch::{HudBatch, HudBatchError};
pub use diagnostics::{HudReadout, HudSettings};

use bytemuck::{Pod, Zeroable};
use std::mem::offset_of;

/// Straight RGBA8, red in the low byte. A zero scale selects a solid rectangle.
/// Glyph bit (x + 5*y) covers one square of `glyph_scale` output pixels per side.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct GpuHudPrimitive {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub rgba: u32,
    pub mask_lo: u32,
    pub mask_hi: u32,
    pub glyph_scale: u32,
}

/// Pixel origin and range in the [`HudBatch`] index array for one touched tile.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct GpuHudTile {
    pub x: u32,
    pub y: u32,
    pub first: u32,
    pub count: u32,
}

const _: () = {
    assert!(size_of::<GpuHudPrimitive>() == 32);
    assert!(offset_of!(GpuHudPrimitive, x) == 0);
    assert!(offset_of!(GpuHudPrimitive, y) == 4);
    assert!(offset_of!(GpuHudPrimitive, width) == 8);
    assert!(offset_of!(GpuHudPrimitive, height) == 12);
    assert!(offset_of!(GpuHudPrimitive, rgba) == 16);
    assert!(offset_of!(GpuHudPrimitive, mask_lo) == 20);
    assert!(offset_of!(GpuHudPrimitive, mask_hi) == 24);
    assert!(offset_of!(GpuHudPrimitive, glyph_scale) == 28);
    assert!(size_of::<GpuHudTile>() == 16);
    assert!(offset_of!(GpuHudTile, x) == 0);
    assert!(offset_of!(GpuHudTile, y) == 4);
    assert!(offset_of!(GpuHudTile, first) == 8);
    assert!(offset_of!(GpuHudTile, count) == 12);
};

/// A draw list for a single output image. Later entries overlay earlier entries.
#[derive(Clone, Debug, Default)]
pub struct HudFrame {
    primitives: Vec<GpuHudPrimitive>,
}

impl HudFrame {
    pub fn is_empty(&self) -> bool {
        self.primitives.is_empty()
    }

    pub fn primitives(&self) -> &[GpuHudPrimitive] {
        &self.primitives
    }

    /// Start a new frame, retaining allocation capacity.
    pub fn clear(&mut self) {
        self.primitives.clear();
    }

    /// Fill a half-open rectangle. Coordinates start at the top left of the output.
    pub fn rect(&mut self, [x, y]: [u32; 2], [width, height]: [u32; 2], rgba: [u8; 4]) {
        if width == 0 || height == 0 || rgba[3] == 0 {
            return;
        }
        self.primitives.push(GpuHudPrimitive {
            x,
            y,
            width,
            height,
            rgba: u32::from_le_bytes(rgba),
            mask_lo: 0,
            mask_hi: 0,
            glyph_scale: 0,
        });
    }

    /// Draw printable ASCII in 6×8 cells, scaled by a positive integer.
    /// Newlines advance by one row. Unsupported characters map to a single '?'.
    pub fn text(&mut self, [left, top]: [u32; 2], text: &str, scale: u32, rgba: [u8; 4]) {
        if scale == 0 || rgba[3] == 0 {
            return;
        }
        let mut x = left;
        let mut y = top;
        let width = scale.saturating_mul(5);
        let height = scale.saturating_mul(7);
        let advance_x = scale.saturating_mul(6);
        let advance_y = scale.saturating_mul(8);
        let rgba = u32::from_le_bytes(rgba);
        for ch in text.chars() {
            match ch {
                '\n' => {
                    x = left;
                    y = y.saturating_add(advance_y);
                    continue;
                }
                '\r' => continue,
                ' ' => {}
                _ => {
                    let mask = font::mask(ch);
                    self.primitives.push(GpuHudPrimitive {
                        x,
                        y,
                        width,
                        height,
                        rgba,
                        mask_lo: mask as u32,
                        mask_hi: (mask >> 32) as u32,
                        glyph_scale: scale,
                    });
                }
            }
            x = x.saturating_add(advance_x);
        }
    }

    /// Draw a left-to-right gauge. The fill fraction is clamped to [0, 1].
    pub fn bar(
        &mut self,
        origin: [u32; 2],
        [width, height]: [u32; 2],
        fraction: f32,
        track: [u8; 4],
        fill: [u8; 4],
    ) {
        self.rect(origin, [width, height], track);
        let filled = (f64::from(width) * f64::from(fraction.clamp(0.0, 1.0))).round() as u32;
        self.rect(origin, [filled, height], fill);
    }

    /// Four short ticks with a one-pixel keyline, leaving the target unobstructed.
    pub fn crosshair(&mut self, center: [u32; 2], scale: u32, rgba: [u8; 4]) {
        if scale == 0 || rgba[3] == 0 {
            return;
        }
        let s = i64::from(scale);
        let [cx, cy] = center.map(|p| i64::from(p) - s / 2);
        let ticks = [
            (cx - 6 * s, cy, 3 * s, s),
            (cx + 4 * s, cy, 3 * s, s),
            (cx, cy - 6 * s, s, 3 * s),
            (cx, cy + 4 * s, s, 3 * s),
        ];
        let pixel = |v: i64| v.clamp(0, i64::from(u32::MAX)) as u32;
        for (pad, color) in [(1, [5, 12, 16, rgba[3] / 2]), (0, rgba)] {
            for (x, y, w, h) in ticks {
                let left = pixel(x - pad);
                let top = pixel(y - pad);
                let size = [pixel(x + w + pad) - left, pixel(y + h + pad) - top];
                self.rect([left, top], size, color);
            }
        }
    }
}

#[cfg(test)]
mod tests;
