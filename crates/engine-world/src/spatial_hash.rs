//! General-purpose 2D (XZ) and 3D spatial hash grid (`SpatialHashGrid`) for O(1)
//! radius and K-nearest-neighbor entity queries (AI perception, crowd CPA avoidance,
//! local interaction lookup) without round-tripping through physics `QueryWorld`.

use engine_core::EntityId;
use glam::{DVec3, IVec3};
use std::collections::HashMap;

/// Dimensionality of spatial bucketing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpatialGridMode {
    /// Buckets strictly on `(x, z)` (`cell.y = 0`), optimal for ground-plane AI & crowds.
    Grid2DXz,
    /// Full 3D `(x, y, z)` bucketing for vertical interiors, flying agents, and multi-story levels.
    Grid3D,
}

/// Entry stored inside a `SpatialHashGrid` cell bucket.
#[derive(Clone, Copy, Debug)]
pub struct SpatialEntry {
    pub entity: EntityId,
    pub position: DVec3,
    pub radius: f32,
    pub mask: u32,
}

/// Uniform-cell spatial hash grid supporting O(1) amortized `upsert`/`remove` and
/// tight radius / nearest-K neighbor queries.
pub struct SpatialHashGrid {
    mode: SpatialGridMode,
    cell_size: f64,
    inv_cell_size: f64,
    buckets: HashMap<IVec3, Vec<SpatialEntry>>,
    locations: HashMap<EntityId, IVec3>,
    max_entry_radius: f64,
}

impl Default for SpatialHashGrid {
    fn default() -> Self {
        Self::new_xz(8.0)
    }
}

impl SpatialHashGrid {
    pub fn new_xz(cell_size_m: f64) -> Self {
        Self::with_mode(SpatialGridMode::Grid2DXz, cell_size_m)
    }

    pub fn new_3d(cell_size_m: f64) -> Self {
        Self::with_mode(SpatialGridMode::Grid3D, cell_size_m)
    }

    pub fn with_mode(mode: SpatialGridMode, cell_size_m: f64) -> Self {
        let cell_size = cell_size_m.max(0.25);
        Self {
            mode,
            cell_size,
            inv_cell_size: 1.0 / cell_size,
            buckets: HashMap::new(),
            locations: HashMap::new(),
            max_entry_radius: 0.0,
        }
    }

    #[inline]
    pub fn mode(&self) -> SpatialGridMode {
        self.mode
    }

    #[inline]
    pub fn cell_size(&self) -> f64 {
        self.cell_size
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.locations.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.locations.is_empty()
    }

    #[inline]
    pub fn cell_of(&self, position: DVec3) -> IVec3 {
        let cx = (position.x * self.inv_cell_size).floor() as i32;
        let cz = (position.z * self.inv_cell_size).floor() as i32;
        let cy = match self.mode {
            SpatialGridMode::Grid2DXz => 0,
            SpatialGridMode::Grid3D => (position.y * self.inv_cell_size).floor() as i32,
        };
        IVec3::new(cx, cy, cz)
    }

    pub fn clear(&mut self) {
        self.buckets.clear();
        self.locations.clear();
        self.max_entry_radius = 0.0;
    }

    /// Insert or update an entity's position, bounding radius, and filter mask.
    pub fn upsert(&mut self, entity: EntityId, position: DVec3, radius: f32, mask: u32) {
        let radius = radius.max(0.0);
        let cell = self.cell_of(position);
        self.max_entry_radius = self.max_entry_radius.max(f64::from(radius));

        if let Some(&prev_cell) = self.locations.get(&entity) {
            if prev_cell == cell {
                if let Some(bucket) = self.buckets.get_mut(&cell)
                    && let Some(e) = bucket.iter_mut().find(|e| e.entity == entity)
                {
                    e.position = position;
                    e.radius = radius;
                    e.mask = mask;
                    return;
                }
            } else {
                self.remove_from_bucket(prev_cell, entity);
            }
        }

        self.locations.insert(entity, cell);
        self.buckets.entry(cell).or_default().push(SpatialEntry {
            entity,
            position,
            radius,
            mask,
        });
    }

    /// Remove `entity` from the grid. Returns `true` if it was present.
    pub fn remove(&mut self, entity: EntityId) -> bool {
        let Some(cell) = self.locations.remove(&entity) else {
            return false;
        };
        self.remove_from_bucket(cell, entity);
        true
    }

    fn remove_from_bucket(&mut self, cell: IVec3, entity: EntityId) {
        if let Some(bucket) = self.buckets.get_mut(&cell) {
            if let Some(pos) = bucket.iter().position(|e| e.entity == entity) {
                bucket.swap_remove(pos);
            }
            if bucket.is_empty() {
                self.buckets.remove(&cell);
            }
        }
    }

    /// Zero-allocation XZ radius query invoking `visit(entry, distance_xz)`.
    pub fn for_each_in_radius_xz(
        &self,
        center: DVec3,
        radius: f64,
        mask: u32,
        mut visit: impl FnMut(SpatialEntry, f64),
    ) {
        if self.is_empty() || radius < 0.0 {
            return;
        }
        let search = radius + self.max_entry_radius;
        let min_x = ((center.x - search) * self.inv_cell_size).floor() as i32;
        let max_x = ((center.x + search) * self.inv_cell_size).floor() as i32;
        let min_z = ((center.z - search) * self.inv_cell_size).floor() as i32;
        let max_z = ((center.z + search) * self.inv_cell_size).floor() as i32;

        match self.mode {
            SpatialGridMode::Grid2DXz => {
                for cz in min_z..=max_z {
                    for cx in min_x..=max_x {
                        if let Some(bucket) = self.buckets.get(&IVec3::new(cx, 0, cz)) {
                            for &entry in bucket {
                                if (entry.mask & mask) == 0 {
                                    continue;
                                }
                                let dx = entry.position.x - center.x;
                                let dz = entry.position.z - center.z;
                                let limit = radius + f64::from(entry.radius);
                                let d2 = dx * dx + dz * dz;
                                if d2 <= limit * limit {
                                    visit(entry, d2.sqrt());
                                }
                            }
                        }
                    }
                }
            }
            SpatialGridMode::Grid3D => {
                // In 3D mode an XZ cylinder query spans occupied vertical buckets matching (cx, cz).
                for (&cell, bucket) in &self.buckets {
                    if cell.x < min_x || cell.x > max_x || cell.z < min_z || cell.z > max_z {
                        continue;
                    }
                    for &entry in bucket {
                        if (entry.mask & mask) == 0 {
                            continue;
                        }
                        let dx = entry.position.x - center.x;
                        let dz = entry.position.z - center.z;
                        let limit = radius + f64::from(entry.radius);
                        let d2 = dx * dx + dz * dz;
                        if d2 <= limit * limit {
                            visit(entry, d2.sqrt());
                        }
                    }
                }
            }
        }
    }

    /// Zero-allocation 3D sphere radius query invoking `visit(entry, distance_3d)`.
    pub fn for_each_in_radius_3d(
        &self,
        center: DVec3,
        radius: f64,
        mask: u32,
        mut visit: impl FnMut(SpatialEntry, f64),
    ) {
        if self.is_empty() || radius < 0.0 {
            return;
        }
        let search = radius + self.max_entry_radius;
        let min_x = ((center.x - search) * self.inv_cell_size).floor() as i32;
        let max_x = ((center.x + search) * self.inv_cell_size).floor() as i32;
        let min_z = ((center.z - search) * self.inv_cell_size).floor() as i32;
        let max_z = ((center.z + search) * self.inv_cell_size).floor() as i32;
        let (min_y, max_y) = match self.mode {
            SpatialGridMode::Grid2DXz => (0, 0),
            SpatialGridMode::Grid3D => (
                ((center.y - search) * self.inv_cell_size).floor() as i32,
                ((center.y + search) * self.inv_cell_size).floor() as i32,
            ),
        };

        for cy in min_y..=max_y {
            for cz in min_z..=max_z {
                for cx in min_x..=max_x {
                    if let Some(bucket) = self.buckets.get(&IVec3::new(cx, cy, cz)) {
                        for &entry in bucket {
                            if (entry.mask & mask) == 0 {
                                continue;
                            }
                            let delta = entry.position - center;
                            let limit = radius + f64::from(entry.radius);
                            let d2 = delta.length_squared();
                            if d2 <= limit * limit {
                                visit(entry, d2.sqrt());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Collect `(EntityId, distance_xz)` within `radius` on the XZ plane.
    pub fn query_radius_xz(
        &self,
        center: DVec3,
        radius: f64,
        mask: u32,
        out: &mut Vec<(EntityId, f64)>,
    ) {
        out.clear();
        self.for_each_in_radius_xz(center, radius, mask, |entry, dist| {
            out.push((entry.entity, dist));
        });
    }

    /// Collect `(EntityId, distance_3d)` within 3D sphere `radius`.
    pub fn query_radius_3d(
        &self,
        center: DVec3,
        radius: f64,
        mask: u32,
        out: &mut Vec<(EntityId, f64)>,
    ) {
        out.clear();
        self.for_each_in_radius_3d(center, radius, mask, |entry, dist| {
            out.push((entry.entity, dist));
        });
    }

    /// Collect up to `k` nearest entities within `max_radius` (3D distance), sorted nearest-first.
    pub fn query_nearest_k(
        &self,
        center: DVec3,
        max_radius: f64,
        k: usize,
        mask: u32,
        out: &mut Vec<(EntityId, f64)>,
    ) {
        out.clear();
        if k == 0 {
            return;
        }
        self.query_radius_3d(center, max_radius, mask, out);
        out.sort_unstable_by(|a, b| {
            a.1.total_cmp(&b.1)
                .then_with(|| a.0.to_u64().cmp(&b.0.to_u64()))
        });
        out.truncate(k);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_hash_2d_and_3d_queries_moves_and_nearest_k() {
        let mut grid2d = SpatialHashGrid::new_xz(4.0);
        let e1 = EntityId::new(1, 1);
        let e2 = EntityId::new(2, 1);
        let e3 = EntityId::new(3, 1);
        grid2d.upsert(e1, DVec3::new(1.0, 0.0, 1.0), 0.5, 0b01);
        grid2d.upsert(e2, DVec3::new(3.0, 10.0, 1.0), 0.5, 0b01);
        grid2d.upsert(e3, DVec3::new(50.0, 0.0, 50.0), 0.5, 0b10);

        let mut out = Vec::new();
        grid2d.query_radius_xz(DVec3::ZERO, 4.0, u32::MAX, &mut out);
        assert_eq!(out.len(), 2);

        // Move e1 across buckets and verify old bucket no longer returns it.
        grid2d.upsert(e1, DVec3::new(25.0, 0.0, 25.0), 0.5, 0b01);
        grid2d.query_radius_xz(DVec3::ZERO, 4.0, u32::MAX, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, e2);

        // 3D grid respects vertical Y separation.
        let mut grid3d = SpatialHashGrid::new_3d(4.0);
        grid3d.upsert(e1, DVec3::new(0.0, 0.0, 1.0), 0.2, 1);
        grid3d.upsert(e2, DVec3::new(0.0, 12.0, 1.0), 0.2, 1);
        grid3d.upsert(e3, DVec3::new(0.0, 0.0, 3.0), 0.2, 1);

        grid3d.query_nearest_k(DVec3::ZERO, 5.0, 1, 1, &mut out);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, e1);

        grid3d.query_radius_3d(DVec3::ZERO, 5.0, 1, &mut out);
        assert_eq!(out.len(), 2);
        assert!(grid3d.remove(e1));
        assert_eq!(grid3d.len(), 2);
    }
}
