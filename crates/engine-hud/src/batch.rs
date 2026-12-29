use crate::{GpuHudPrimitive, GpuHudTile, HudFrame};
use engine_gpu_abi::HUD_TILE_SIZE;
use std::collections::HashMap;

/// Compact upload arrays and a CPU-only sparse lookup, all reusable across frames.
#[derive(Debug, Default)]
pub struct HudBatch {
    pub tiles: Vec<GpuHudTile>,
    pub indices: Vec<u32>,
    tile_ids: HashMap<[u32; 2], usize>,
}

impl HudBatch {
    /// Bin clipped primitive bounds. Each tile owns a disjoint, ordered index range.
    /// A single upload must fit the GPU's 32-bit primitive and index address spaces.
    pub fn prepare(&mut self, frame: &HudFrame, extent: [u32; 2]) {
        self.tiles.clear();
        self.indices.clear();
        self.tile_ids.clear();
        if frame.is_empty() || extent.contains(&0) {
            return;
        }
        let primitives = frame.primitives();
        let count = u32::try_from(primitives.len()).expect("HUD primitive count exceeds u32");
        let mut total = 0_u32;
        for primitive in primitives {
            let Some(bounds) = TileBounds::clipped(primitive, extent) else {
                continue;
            };
            total = total
                .checked_add(bounds.count())
                .expect("HUD index count exceeds u32");
            bounds.visit(|[tx, ty]| {
                let id = self.tile_ids.entry([tx, ty]).or_insert_with(|| {
                    self.tiles.push(GpuHudTile {
                        x: tx * HUD_TILE_SIZE,
                        y: ty * HUD_TILE_SIZE,
                        first: 0,
                        count: 0,
                    });
                    self.tiles.len() - 1
                });
                self.tiles[*id].count += 1;
            });
        }
        if self.tiles.is_empty() {
            return;
        }
        self.indices.resize(total as usize, 0);

        // Use first as an exclusive end cursor. Reverse traversal restores both
        // the start offsets and painter order without sorting or extra cursors.
        let mut end = 0;
        for tile in &mut self.tiles {
            end += tile.count;
            tile.first = end;
        }
        for (index, primitive) in (0..count).zip(primitives).rev() {
            if let Some(bounds) = TileBounds::clipped(primitive, extent) {
                bounds.visit(|coord| {
                    let tile = &mut self.tiles[self.tile_ids[&coord]];
                    tile.first -= 1;
                    self.indices[tile.first as usize] = index;
                });
            }
        }
    }
}

/// Inclusive tile coordinates. Convert to pixel origins only after clipping.
struct TileBounds {
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
}

impl TileBounds {
    fn clipped(p: &GpuHudPrimitive, [width, height]: [u32; 2]) -> Option<Self> {
        debug_assert!(p.width > 0 && p.height > 0);
        if p.x >= width || p.y >= height {
            return None;
        }
        let end_x = p.x.saturating_add(p.width).min(width);
        let end_y = p.y.saturating_add(p.height).min(height);
        Some(Self {
            left: p.x / HUD_TILE_SIZE,
            top: p.y / HUD_TILE_SIZE,
            right: (end_x - 1) / HUD_TILE_SIZE,
            bottom: (end_y - 1) / HUD_TILE_SIZE,
        })
    }

    fn count(&self) -> u32 {
        (self.right - self.left + 1)
            .checked_mul(self.bottom - self.top + 1)
            .expect("HUD primitive covers more than u32::MAX tiles")
    }

    fn visit(&self, mut visit: impl FnMut([u32; 2])) {
        for y in self.top..=self.bottom {
            for x in self.left..=self.right {
                visit([x, y]);
            }
        }
    }
}
