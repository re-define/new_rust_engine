//! Loose Hierarchical Spatial Partition Grid (`LooseHierarchicalGrid`), inspired by
//! UE 5.10 `URuntimePartitionLHGrid`.
//!
//! - Power-of-two hierarchical cell levels: level `L` has cell width `base_cell_size_m * 2^L`.
//! - Loose boundary overhang tolerance (`overhang_ratio = 0.25` = 1/4 cell width): actors
//!   straddling a cell edge by up to 25% of the cell width stay at level `L` without
//!   splitting or promoting prematurely; genuinely huge landmarks automatically promote
//!   to coarser levels where their AABB fits comfortably.
//! - Optional 3D vertical partitioning (`enable_vertical: bool`) for multi-story interiors,
//!   caverns, and vertical cities while keeping flat 2D XZ as the fast default.

use glam::{DVec3, IVec3};
use std::{collections::HashMap, hash::Hash};

/// Configuration for `LooseHierarchicalGrid`.
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LhGridConfig {
    /// Level-0 cell width in metres (level `L` uses `base_cell_size_m * 2^L`).
    pub base_cell_size_m: f64,
    /// Total hierarchical levels (`1..=12`, default `6`).
    pub max_levels: u8,
    /// Loose cell overhang ratio relative to cell width (default `0.25` = UE 5.10 1/4-cell tolerance).
    pub overhang_ratio: f64,
    /// When `true`, partitions vertically along Y in addition to X and Z.
    pub enable_vertical: bool,
}

impl Default for LhGridConfig {
    fn default() -> Self {
        Self {
            base_cell_size_m: 128.0,
            max_levels: 6,
            overhang_ratio: 0.25,
            enable_vertical: false,
        }
    }
}

/// Hierarchical cell address `(level, coord)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct LhCellId {
    pub level: u8,
    pub coord: IVec3,
}

/// Stored item entry inside a `LooseHierarchicalGrid` cell.
#[derive(Clone, Copy, Debug)]
pub struct LhGridItem<T: Copy> {
    pub id: T,
    pub min: DVec3,
    pub max: DVec3,
    pub cell: LhCellId,
}

/// Multi-level loose hierarchical grid with automatic landmark promotion and optional 3D cells.
pub struct LooseHierarchicalGrid<T: Copy + Eq + Hash> {
    config: LhGridConfig,
    cells: HashMap<LhCellId, Vec<LhGridItem<T>>>,
    item_cells: HashMap<T, LhCellId>,
    level_counts: Vec<usize>,
}

impl<T: Copy + Eq + Hash> Default for LooseHierarchicalGrid<T> {
    fn default() -> Self {
        Self::new(LhGridConfig::default())
    }
}

impl<T: Copy + Eq + Hash> LooseHierarchicalGrid<T> {
    pub fn new(config: LhGridConfig) -> Self {
        let max_levels = config.max_levels.clamp(1, 12);
        let cfg = LhGridConfig {
            base_cell_size_m: config.base_cell_size_m.max(1.0),
            max_levels,
            overhang_ratio: config.overhang_ratio.clamp(0.0, 0.5),
            enable_vertical: config.enable_vertical,
        };
        Self {
            config: cfg,
            cells: HashMap::new(),
            item_cells: HashMap::new(),
            level_counts: vec![0; max_levels as usize],
        }
    }

    #[inline]
    pub fn config(&self) -> LhGridConfig {
        self.config
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.item_cells.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.item_cells.is_empty()
    }

    #[inline]
    pub fn cell_size(&self, level: u8) -> f64 {
        self.config.base_cell_size_m * f64::from(1u32 << level.min(self.config.max_levels - 1))
    }

    #[inline]
    pub fn coord_at_level(&self, point: DVec3, level: u8) -> IVec3 {
        let inv = 1.0 / self.cell_size(level);
        let cx = (point.x * inv).floor() as i32;
        let cz = (point.z * inv).floor() as i32;
        let cy = if self.config.enable_vertical {
            (point.y * inv).floor() as i32
        } else {
            0
        };
        IVec3::new(cx, cy, cz)
    }

    /// Select the finest level `L` whose loose cell box `[origin - pad, origin + size + pad]`
    /// completely encloses `[min, max]`. Oversized landmarks automatically promote up levels.
    pub fn select_cell(&self, min: DVec3, max: DVec3) -> LhCellId {
        let center = (min + max) * 0.5;
        let last = self.config.max_levels - 1;
        for level in 0..=last {
            let size = self.cell_size(level);
            let pad = size * self.config.overhang_ratio;
            let coord = self.coord_at_level(center, level);
            let origin = DVec3::new(
                f64::from(coord.x) * size,
                if self.config.enable_vertical {
                    f64::from(coord.y) * size
                } else {
                    0.0
                },
                f64::from(coord.z) * size,
            );
            let fits_xz = min.x >= origin.x - pad
                && max.x <= origin.x + size + pad
                && min.z >= origin.z - pad
                && max.z <= origin.z + size + pad;
            let fits_y = !self.config.enable_vertical
                || (min.y >= origin.y - pad && max.y <= origin.y + size + pad);
            if (fits_xz && fits_y) || level == last {
                return LhCellId { level, coord };
            }
        }
        LhCellId {
            level: last,
            coord: self.coord_at_level(center, last),
        }
    }

    /// Insert or relocate an item with bounds `[min, max]` into its appropriate loose level cell.
    pub fn insert(&mut self, id: T, min: DVec3, max: DVec3) -> LhCellId {
        let bmin = min.min(max);
        let bmax = min.max(max);
        let cell = self.select_cell(bmin, bmax);

        if let Some(prev) = self.item_cells.get(&id).copied() {
            if prev == cell {
                if let Some(items) = self.cells.get_mut(&cell)
                    && let Some(slot) = items.iter_mut().find(|it| it.id == id)
                {
                    slot.min = bmin;
                    slot.max = bmax;
                    return cell;
                }
            } else {
                self.remove(id);
            }
        }

        self.item_cells.insert(id, cell);
        self.level_counts[cell.level as usize] += 1;
        self.cells.entry(cell).or_default().push(LhGridItem {
            id,
            min: bmin,
            max: bmax,
            cell,
        });
        cell
    }

    pub fn remove(&mut self, id: T) -> Option<LhCellId> {
        let cell = self.item_cells.remove(&id)?;
        self.level_counts[cell.level as usize] =
            self.level_counts[cell.level as usize].saturating_sub(1);
        if let Some(items) = self.cells.get_mut(&cell) {
            if let Some(pos) = items.iter().position(|it| it.id == id) {
                items.swap_remove(pos);
            }
            if items.is_empty() {
                self.cells.remove(&cell);
            }
        }
        Some(cell)
    }

    pub fn cell_of(&self, id: T) -> Option<LhCellId> {
        self.item_cells.get(&id).copied()
    }

    pub fn items_in_cell(&self, cell: LhCellId) -> &[LhGridItem<T>] {
        self.cells.get(&cell).map_or(&[], Vec::as_slice)
    }

    pub fn level_counts(&self) -> &[usize] {
        &self.level_counts
    }

    /// Query all items whose AABB overlaps `[qmin, qmax]` across all occupied hierarchical levels.
    pub fn query_aabb(&self, qmin: DVec3, qmax: DVec3, out: &mut Vec<T>) {
        out.clear();
        if self.is_empty() {
            return;
        }
        let bmin = qmin.min(qmax);
        let bmax = qmin.max(qmax);
        for level in 0..self.config.max_levels {
            if self.level_counts[level as usize] == 0 {
                continue;
            }
            let size = self.cell_size(level);
            let pad = size * self.config.overhang_ratio;
            let expanded_min = bmin - DVec3::splat(pad);
            let expanded_max = bmax + DVec3::splat(pad);
            let cmin = self.coord_at_level(expanded_min, level);
            let cmax = self.coord_at_level(expanded_max, level);

            let y_range = if self.config.enable_vertical {
                cmin.y..=cmax.y
            } else {
                0..=0
            };

            for cy in y_range {
                for cz in cmin.z..=cmax.z {
                    for cx in cmin.x..=cmax.x {
                        let key = LhCellId {
                            level,
                            coord: IVec3::new(cx, cy, cz),
                        };
                        if let Some(items) = self.cells.get(&key) {
                            for item in items {
                                if item.max.x >= bmin.x
                                    && item.min.x <= bmax.x
                                    && item.max.z >= bmin.z
                                    && item.min.z <= bmax.z
                                    && (!self.config.enable_vertical
                                        || (item.max.y >= bmin.y && item.min.y <= bmax.y))
                                {
                                    out.push(item.id);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    /// Query all items intersecting the sphere `(center, radius)`.
    pub fn query_sphere(&self, center: DVec3, radius: f64, out: &mut Vec<T>) {
        let r = radius.max(0.0);
        let r2 = r * r;
        let bmin = center - DVec3::splat(r);
        let bmax = center + DVec3::splat(r);
        out.clear();
        if self.is_empty() {
            return;
        }
        for level in 0..self.config.max_levels {
            if self.level_counts[level as usize] == 0 {
                continue;
            }
            let size = self.cell_size(level);
            let pad = size * self.config.overhang_ratio;
            let cmin = self.coord_at_level(bmin - DVec3::splat(pad), level);
            let cmax = self.coord_at_level(bmax + DVec3::splat(pad), level);
            let y_range = if self.config.enable_vertical {
                cmin.y..=cmax.y
            } else {
                0..=0
            };
            for cy in y_range {
                for cz in cmin.z..=cmax.z {
                    for cx in cmin.x..=cmax.x {
                        let key = LhCellId {
                            level,
                            coord: IVec3::new(cx, cy, cz),
                        };
                        if let Some(items) = self.cells.get(&key) {
                            for item in items {
                                let clamped = center.clamp(item.min, item.max);
                                let d2 = if self.config.enable_vertical {
                                    center.distance_squared(clamped)
                                } else {
                                    let dx = center.x - clamped.x;
                                    let dz = center.z - clamped.z;
                                    dx * dx + dz * dz
                                };
                                if d2 <= r2 {
                                    out.push(item.id);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loose_grid_tolerates_quarter_cell_overhang_and_promotes_large_landmarks() {
        let mut grid = LooseHierarchicalGrid::<u32>::new(LhGridConfig {
            base_cell_size_m: 100.0,
            max_levels: 5,
            overhang_ratio: 0.25,
            enable_vertical: false,
        });

        // Prop straddling x = 100 boundary by 15m (< 25m overhang): stays cleanly at Level 0!
        let c_small = grid.insert(
            1,
            DVec3::new(80.0, 0.0, 10.0),
            DVec3::new(115.0, 10.0, 30.0),
        );
        assert_eq!(c_small.level, 0);

        // Huge castle spanning 260m: cannot fit in Level 0 (max loose span 150m), promotes to Level 1 (200m + 2*50m = 300m)!
        let c_castle = grid.insert(
            2,
            DVec3::new(-10.0, 0.0, -10.0),
            DVec3::new(250.0, 60.0, 220.0),
        );
        assert!(c_castle.level >= 1);

        // Query inside cell (1,0,0) catches BOTH the overhanging Level-0 prop and the promoted castle!
        let mut hits = Vec::new();
        grid.query_aabb(
            DVec3::new(105.0, 0.0, 15.0),
            DVec3::new(120.0, 5.0, 25.0),
            &mut hits,
        );
        assert!(hits.contains(&1));
        assert!(hits.contains(&2));
    }

    #[test]
    fn vertical_3d_mode_separates_multi_story_levels() {
        let mut grid = LooseHierarchicalGrid::<u32>::new(LhGridConfig {
            base_cell_size_m: 32.0,
            max_levels: 4,
            overhang_ratio: 0.25,
            enable_vertical: true,
        });
        let floor0 = grid.insert(10, DVec3::new(1.0, 1.0, 1.0), DVec3::new(5.0, 5.0, 5.0));
        let floor3 = grid.insert(20, DVec3::new(1.0, 98.0, 1.0), DVec3::new(5.0, 102.0, 5.0));
        assert_eq!(floor0.coord.y, 0);
        assert_eq!(floor3.coord.y, 3);

        let mut hits = Vec::new();
        grid.query_sphere(DVec3::new(3.0, 100.0, 3.0), 10.0, &mut hits);
        assert_eq!(hits, vec![20]);
    }
}
