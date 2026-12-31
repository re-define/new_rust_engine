use crate::{GpuHudPrimitive, GpuHudTile, HudFrame};
use engine_gpu_abi::HUD_TILE_SIZE;
use std::collections::{HashMap, TryReserveError};
use std::fmt;

/// A rejected display list is never dispatched to the GPU.
#[derive(Debug)]
pub enum HudBatchError {
    PrimitiveLimit,
    IndexLimit,
    Allocation(TryReserveError),
}

impl fmt::Display for HudBatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::PrimitiveLimit => f.write_str("HUD primitive count exceeds u32"),
            Self::IndexLimit => f.write_str("HUD index count exceeds u32"),
            Self::Allocation(error) => write!(f, "allocating HUD tile lists: {error}"),
        }
    }
}

impl std::error::Error for HudBatchError {}

impl From<TryReserveError> for HudBatchError {
    fn from(error: TryReserveError) -> Self {
        Self::Allocation(error)
    }
}

/// Compact upload arrays and CPU-only binning scratch, all reusable across frames.
#[derive(Debug, Default)]
pub struct HudBatch {
    pub tiles: Vec<GpuHudTile>,
    pub indices: Vec<u32>,
    tile_ids: HashMap<[u32; 2], u32>,
    hits: Vec<u32>,
}

impl HudBatch {
    /// Bin clipped primitive bounds. Each tile owns a disjoint, ordered index range.
    ///
    /// Reject oversized lists before any tile allocation. A failed frame
    /// leaves both public slices empty and the batch reusable.
    pub fn prepare(&mut self, frame: &HudFrame, extent: [u32; 2]) -> Result<(), HudBatchError> {
        self.tiles.clear();
        self.indices.clear();
        self.tile_ids.clear();
        self.hits.clear();
        if frame.is_empty() || extent.contains(&0) {
            return Ok(());
        }
        let primitives = frame.primitives();
        let count = u32::try_from(primitives.len()).map_err(|_| HudBatchError::PrimitiveLimit)?;
        let visible = (0..count)
            .zip(primitives)
            .filter_map(|(index, p)| TileBounds::clipped(p, extent).map(|bounds| (index, bounds)));
        // A later primitive can overflow the batch after billions of valid hits.
        // Check all bounds before allocating or iterating any of those tiles.
        let total = visible.clone().try_fold(0_u32, |sum, (_, bounds)| {
            u32::try_from(u64::from(sum) + bounds.count()).map_err(|_| HudBatchError::IndexLimit)
        })? as usize;
        if total == 0 {
            return Ok(());
        }
        self.hits.try_reserve(total)?;
        self.indices.try_reserve(total)?;
        self.count_hits(visible.clone().map(|(_, bounds)| bounds))
            .inspect_err(|_| self.tiles.clear())?;
        self.indices.resize(total, 0);

        // Use first as an exclusive end cursor. Consume each primitive's hit
        // range in reverse painter order without hashing its tile coordinates again.
        let mut end = 0;
        for tile in &mut self.tiles {
            end += tile.count;
            tile.first = end;
        }
        let mut hits = self.hits.as_slice();
        for (index, bounds) in visible.rev() {
            let (rest, current) = hits.split_at(hits.len() - bounds.count() as usize);
            for &id in current {
                let tile = &mut self.tiles[id as usize];
                tile.first -= 1;
                self.indices[tile.first as usize] = index;
            }
            hits = rest;
        }
        debug_assert!(hits.is_empty());
        Ok(())
    }

    fn count_hits(
        &mut self,
        visible: impl Iterator<Item = TileBounds>,
    ) -> Result<(), HudBatchError> {
        for [tx, ty] in visible.flat_map(TileBounds::coords) {
            // Grow with distinct tiles only. Many overlapping glyphs can have
            // far more hits than tiles, even on a small display.
            if self.tile_ids.len() == self.tile_ids.capacity() {
                self.tile_ids.try_reserve(1)?;
            }
            if self.tiles.len() == self.tiles.capacity() {
                self.tiles.try_reserve(1)?;
            }
            let id = self.tile_ids.entry([tx, ty]).or_insert_with(|| {
                let id = self.tiles.len() as u32;
                self.tiles.push(GpuHudTile {
                    x: tx * HUD_TILE_SIZE,
                    y: ty * HUD_TILE_SIZE,
                    first: 0,
                    count: 0,
                });
                id
            });
            self.tiles[*id as usize].count += 1;
            self.hits.push(*id);
        }
        Ok(())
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

    fn count(&self) -> u64 {
        u64::from(self.right - self.left + 1) * u64::from(self.bottom - self.top + 1)
    }

    fn coords(self) -> impl Iterator<Item = [u32; 2]> {
        (self.top..=self.bottom).flat_map(move |y| (self.left..=self.right).map(move |x| [x, y]))
    }
}
