//! UE 5.10 `FSceneCulling`-inspired Hierarchical Spatial Hash Grid for Multi-View Coarse Culling.
//!
//! Organizes GPU scene instances into power-of-two spatial scale levels
//! $\ell = \lceil \log_2(\max(2 R / S_0, 1)) \rceil$, grouped into $8\times 8\times 8$ block cells
//! with 64-bit $4\times 4\times 4$ `coarse_cell_mask` bitmasks and 64-instance `InstanceChunk`s
//! packed into 20-byte `PackedChunkAttributes`. A single multi-view frustum pass culls up to
//! 32 concurrent views (main camera + VSM shadow clipmaps + local lights) in $O(\text{visible chunks})$.

use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec3};
use std::collections::HashMap;

/// Base spatial hash cell width $S_0$ at scale level 0 (meters).
pub const BASE_CELL_SIZE_M: f32 = 8.0;
/// Number of spatial cells per axis inside one hierarchical block ($8\times 8\times 8 = 512$).
pub const BLOCK_CELLS_DIM: i32 = 8;
/// Maximum instances packed into one GPU cull chunk (matches one 64-lane wave).
pub const MAX_INSTANCES_PER_CHUNK: usize = 64;
/// Maximum simultaneous views culled in one pass (32-bit `active_view_mask`).
pub const MAX_CULL_VIEWS: usize = 32;

/// Hierarchical spatial hash coordinate `(level, x, y, z)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SpatialCellCoord {
    pub level: i8,
    pub x: i32,
    pub y: i32,
    pub z: i32,
}

impl SpatialCellCoord {
    /// Map a bounding sphere `(center, radius)` to its scale level $\ell$ and integer cell index.
    #[inline]
    pub fn for_sphere(center: Vec3, radius: f32, base_cell_size: f32) -> Self {
        let s0 = base_cell_size.max(0.25);
        let diameter = (radius.max(0.0) * 2.0).max(s0);
        let ratio = (diameter / s0).max(1.0);
        let level = ratio.log2().ceil().clamp(0.0, 15.0) as i8;
        let cell_size = s0 * (1u32 << (level as u32)) as f32;
        let inv = 1.0 / cell_size;
        Self {
            level,
            x: (center.x * inv).floor() as i32,
            y: (center.y * inv).floor() as i32,
            z: (center.z * inv).floor() as i32,
        }
    }

    /// Parent $8\times 8\times 8$ block coordinate containing this cell.
    #[inline]
    pub const fn block_coord(self) -> Self {
        Self {
            level: self.level,
            x: self.x.div_euclid(BLOCK_CELLS_DIM),
            y: self.y.div_euclid(BLOCK_CELLS_DIM),
            z: self.z.div_euclid(BLOCK_CELLS_DIM),
        }
    }

    /// Local $4\times 4\times 4$ coarse sub-cell occupancy bit (`1u64 << (0..64)`) inside the parent block.
    #[inline]
    pub const fn coarse_sub_cell_bit(self) -> u64 {
        let lx = (self.x.rem_euclid(BLOCK_CELLS_DIM) / 2) as u32;
        let ly = (self.y.rem_euclid(BLOCK_CELLS_DIM) / 2) as u32;
        let lz = (self.z.rem_euclid(BLOCK_CELLS_DIM) / 2) as u32;
        let bit = lx | (ly << 2) | (lz << 4);
        1u64 << bit
    }

    /// World-space AABB `(min, max)` of this single cell.
    #[inline]
    pub fn cell_bounds(self, base_cell_size: f32) -> (Vec3, Vec3) {
        let cell_size = base_cell_size.max(0.25) * (1u32 << (self.level.max(0) as u32)) as f32;
        let min = Vec3::new(
            self.x as f32 * cell_size,
            self.y as f32 * cell_size,
            self.z as f32 * cell_size,
        );
        (min, min + Vec3::splat(cell_size))
    }

    /// World-space AABB `(min, max)` of an $8\times 8\times 8$ block coordinate.
    #[inline]
    pub fn block_bounds(self, base_cell_size: f32) -> (Vec3, Vec3) {
        let block_size = base_cell_size.max(0.25)
            * (1u32 << (self.level.max(0) as u32)) as f32
            * BLOCK_CELLS_DIM as f32;
        let min = Vec3::new(
            self.x as f32 * block_size,
            self.y as f32 * block_size,
            self.z as f32 * block_size,
        );
        (min, min + Vec3::splat(block_size))
    }
}

/// 20-byte GPU-ready packed chunk descriptor mirroring UE 5.10 `FPackedChunkAttributes`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PackedChunkAttributes {
    /// Start index into the flattened GPU instance-slot table.
    pub instance_offset: u32,
    /// Low 8 bits: instance count (`1..=64`); bits 8..15: spatial scale level; bits 16..31: flags.
    pub count_level_flags: u32,
    /// Quantized cell coordinates `(x, y, z)` clamped to `i16`.
    pub cell_xyz: [i16; 3],
    /// Quantized half-extents `(hx, hy, hz)` in decimetres (up to 6.5 km per chunk).
    pub half_extent_dm: [u16; 3],
}
const _: () = assert!(std::mem::size_of::<PackedChunkAttributes>() == 20);

/// Single up-to-64-instance spatial chunk belonging to one `SpatialCellCoord`.
#[derive(Clone, Debug)]
pub struct InstanceChunk {
    pub chunk_id: u32,
    pub cell: SpatialCellCoord,
    pub instances: Vec<u32>,
    pub bounds_min: Vec3,
    pub bounds_max: Vec3,
    pub coarse_cell_mask: u64,
}

impl InstanceChunk {
    fn new(chunk_id: u32, cell: SpatialCellCoord) -> Self {
        Self {
            chunk_id,
            cell,
            instances: Vec::with_capacity(16),
            bounds_min: Vec3::splat(f32::INFINITY),
            bounds_max: Vec3::splat(f32::NEG_INFINITY),
            coarse_cell_mask: cell.coarse_sub_cell_bit(),
        }
    }

    pub fn pack_attributes(&self, instance_offset: u32, flags: u16) -> PackedChunkAttributes {
        let count = (self.instances.len() as u32).min(MAX_INSTANCES_PER_CHUNK as u32);
        let level = (self.cell.level.max(0) as u32) & 0xFF;
        let half = ((self.bounds_max - self.bounds_min) * 0.5).max(Vec3::ZERO);
        let to_dm = |v: f32| (v * 10.0).clamp(0.0, u16::MAX as f32).round() as u16;
        PackedChunkAttributes {
            instance_offset,
            count_level_flags: count | (level << 8) | (u32::from(flags) << 16),
            cell_xyz: [
                self.cell.x.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                self.cell.y.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
                self.cell.z.clamp(i16::MIN as i32, i16::MAX as i32) as i16,
            ],
            half_extent_dm: [to_dm(half.x), to_dm(half.y), to_dm(half.z)],
        }
    }
}

/// View frustum with 6 inward-pointing normalized planes and its bit in `active_view_mask`.
#[derive(Clone, Copy, Debug)]
pub struct CullViewFrustum {
    /// `[nx, ny, nz, d]` where `nx*x + ny*y + nz*z + d >= 0` is inside the frustum.
    pub planes: [[f32; 4]; 6],
    pub view_mask_bit: u32,
}

impl CullViewFrustum {
    /// Extract 6 inward-pointing frustum planes from a column-major `view_proj` matrix
    /// (supports standard `[0, 1]` and reverse-Z `[1, 0]` Vulkan clip space).
    pub fn from_view_proj(vp: Mat4, view_index: u32) -> Self {
        let r0 = vp.row(0);
        let r1 = vp.row(1);
        let r2 = vp.row(2);
        let r3 = vp.row(3);
        let norm = |v: glam::Vec4| -> [f32; 4] {
            let len = v.truncate().length();
            if len > 1e-8 {
                (v / len).to_array()
            } else {
                [0.0, 0.0, 0.0, 1.0]
            }
        };
        let planes = [
            norm(r3 + r0), // Left
            norm(r3 - r0), // Right
            norm(r3 + r1), // Bottom
            norm(r3 - r1), // Top
            norm(r2),      // Near/Far Z >= 0
            norm(r3 - r2), // Far/Near Z <= W
        ];
        Self {
            planes,
            view_mask_bit: 1u32 << (view_index.min((MAX_CULL_VIEWS - 1) as u32)),
        }
    }

    /// Construct an axis-aligned orthographic/clipmap cull volume (e.g. VSM shadow clipmap).
    pub fn from_aabb(min: Vec3, max: Vec3, view_index: u32) -> Self {
        Self {
            planes: [
                [1.0, 0.0, 0.0, -min.x],
                [-1.0, 0.0, 0.0, max.x],
                [0.0, 1.0, 0.0, -min.y],
                [0.0, -1.0, 0.0, max.y],
                [0.0, 0.0, 1.0, -min.z],
                [0.0, 0.0, -1.0, max.z],
            ],
            view_mask_bit: 1u32 << (view_index.min((MAX_CULL_VIEWS - 1) as u32)),
        }
    }

    /// Exact P-vertex AABB vs 6-plane frustum intersection test.
    #[inline]
    pub fn intersects_aabb(&self, min: Vec3, max: Vec3) -> bool {
        for &[nx, ny, nz, d] in &self.planes {
            let px = if nx >= 0.0 { max.x } else { min.x };
            let py = if ny >= 0.0 { max.y } else { min.y };
            let pz = if nz >= 0.0 { max.z } else { min.z };
            if nx * px + ny * py + nz * pz + d < 0.0 {
                return false;
            }
        }
        true
    }
}

/// Output work item emitted by coarse multi-view spatial culling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CullWorkItem {
    pub chunk_id: u32,
    /// Bitmask of views (`0..32`) whose frustum intersects this chunk.
    pub active_view_mask: u32,
    pub instance_count: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SpatialCullingStats {
    pub total_instances: usize,
    pub active_chunks: usize,
    pub active_blocks: usize,
    pub max_level: i8,
}

#[derive(Clone, Copy, Debug)]
struct InstanceRecord {
    cell: SpatialCellCoord,
    chunk_id: u32,
    center: Vec3,
    radius: f32,
}

#[derive(Default)]
struct SpatialBlock {
    coarse_mask: u64,
    bounds_min: Vec3,
    bounds_max: Vec3,
    chunk_ids: Vec<u32>,
}

/// Incremental hierarchical spatial hash index powering O(visible chunks) multi-view coarse culling.
pub struct SpatialHashSceneIndex {
    base_cell_size: f32,
    chunks: Vec<Option<InstanceChunk>>,
    free_chunks: Vec<u32>,
    cell_chunks: HashMap<SpatialCellCoord, Vec<u32>>,
    blocks: HashMap<SpatialCellCoord, SpatialBlock>,
    /// Flat slot-indexed table (`slot -> InstanceRecord`) avoiding SipHash lookups in `upsert`/`remove`.
    instances: Vec<Option<InstanceRecord>>,
    instance_count: usize,
}

impl Default for SpatialHashSceneIndex {
    fn default() -> Self {
        Self::new(BASE_CELL_SIZE_M)
    }
}

impl SpatialHashSceneIndex {
    pub fn new(base_cell_size: f32) -> Self {
        Self {
            base_cell_size: base_cell_size.max(0.25),
            chunks: Vec::new(),
            free_chunks: Vec::new(),
            cell_chunks: HashMap::new(),
            blocks: HashMap::new(),
            instances: Vec::new(),
            instance_count: 0,
        }
    }

    pub fn clear(&mut self) {
        self.chunks.clear();
        self.free_chunks.clear();
        self.cell_chunks.clear();
        self.blocks.clear();
        self.instances.clear();
        self.instance_count = 0;
    }

    /// Incrementally insert or update an instance's bounding sphere.
    /// Fast path when the instance stays inside the same spatial cell.
    pub fn upsert(&mut self, instance_id: u32, center: Vec3, radius: f32) {
        if !center.is_finite() || !radius.is_finite() {
            return;
        }
        let r = radius.max(0.0);
        let cell = SpatialCellCoord::for_sphere(center, r, self.base_cell_size);
        let inst_min = center - Vec3::splat(r);
        let inst_max = center + Vec3::splat(r);

        let slot = instance_id as usize;
        if let Some(Some(rec)) = self.instances.get_mut(slot) {
            if rec.cell == cell {
                rec.center = center;
                rec.radius = r;
                if let Some(chunk) = self.chunks[rec.chunk_id as usize].as_mut() {
                    chunk.bounds_min = chunk.bounds_min.min(inst_min);
                    chunk.bounds_max = chunk.bounds_max.max(inst_max);
                }
                let bcoord = cell.block_coord();
                if let Some(block) = self.blocks.get_mut(&bcoord) {
                    block.bounds_min = block.bounds_min.min(inst_min);
                    block.bounds_max = block.bounds_max.max(inst_max);
                }
                return;
            }
            // Moved across spatial cell or scale level: remove from old chunk first.
            let old = *rec;
            self.remove_from_chunk(instance_id, old.cell, old.chunk_id);
        } else {
            self.instance_count += 1;
        }

        let chunk_id = self.acquire_chunk_for_cell(cell);
        let chunk = self.chunks[chunk_id as usize]
            .as_mut()
            .expect("acquired chunk exists");
        chunk.instances.push(instance_id);
        chunk.bounds_min = chunk.bounds_min.min(inst_min);
        chunk.bounds_max = chunk.bounds_max.max(inst_max);

        let bcoord = cell.block_coord();
        let block = self.blocks.entry(bcoord).or_insert_with(|| {
            let (bmin, bmax) = bcoord.block_bounds(self.base_cell_size);
            SpatialBlock {
                coarse_mask: 0,
                bounds_min: bmin,
                bounds_max: bmax,
                chunk_ids: Vec::new(),
            }
        });
        block.coarse_mask |= cell.coarse_sub_cell_bit();
        block.bounds_min = block.bounds_min.min(inst_min);
        block.bounds_max = block.bounds_max.max(inst_max);
        if !block.chunk_ids.contains(&chunk_id) {
            block.chunk_ids.push(chunk_id);
        }

        if slot >= self.instances.len() {
            self.instances.resize(slot + 1, None);
        }
        self.instances[slot] = Some(InstanceRecord {
            cell,
            chunk_id,
            center,
            radius: r,
        });
    }

    pub fn remove(&mut self, instance_id: u32) -> bool {
        let Some(entry) = self.instances.get_mut(instance_id as usize) else {
            return false;
        };
        let Some(rec) = entry.take() else {
            return false;
        };
        self.instance_count -= 1;
        self.remove_from_chunk(instance_id, rec.cell, rec.chunk_id);
        true
    }

    fn acquire_chunk_for_cell(&mut self, cell: SpatialCellCoord) -> u32 {
        if let Some(ids) = self.cell_chunks.get(&cell) {
            for &cid in ids {
                if let Some(c) = self.chunks[cid as usize].as_ref()
                    && c.instances.len() < MAX_INSTANCES_PER_CHUNK
                {
                    return cid;
                }
            }
        }
        let cid = if let Some(reused) = self.free_chunks.pop() {
            self.chunks[reused as usize] = Some(InstanceChunk::new(reused, cell));
            reused
        } else {
            let cid = self.chunks.len() as u32;
            self.chunks.push(Some(InstanceChunk::new(cid, cell)));
            cid
        };
        self.cell_chunks.entry(cell).or_default().push(cid);
        cid
    }

    fn remove_from_chunk(&mut self, instance_id: u32, cell: SpatialCellCoord, chunk_id: u32) {
        let Some(chunk) = self.chunks[chunk_id as usize].as_mut() else {
            return;
        };
        if let Some(pos) = chunk.instances.iter().position(|&id| id == instance_id) {
            chunk.instances.swap_remove(pos);
        }
        if chunk.instances.is_empty() {
            self.chunks[chunk_id as usize] = None;
            self.free_chunks.push(chunk_id);
            let mut cell_empty = false;
            if let Some(list) = self.cell_chunks.get_mut(&cell) {
                list.retain(|&id| id != chunk_id);
                cell_empty = list.is_empty();
            }
            if cell_empty {
                self.cell_chunks.remove(&cell);
            }
            let bcoord = cell.block_coord();
            let mut block_empty = false;
            if let Some(block) = self.blocks.get_mut(&bcoord) {
                block.chunk_ids.retain(|&id| id != chunk_id);
                block_empty = block.chunk_ids.is_empty();
                if !block_empty && cell_empty {
                    // Recompute 64-bit coarse mask from remaining chunks in this block.
                    let mut mask = 0u64;
                    for &cid in &block.chunk_ids {
                        if let Some(c) = self.chunks[cid as usize].as_ref() {
                            mask |= c.coarse_cell_mask;
                        }
                    }
                    block.coarse_mask = mask;
                }
            }
            if block_empty {
                self.blocks.remove(&bcoord);
            }
        }
    }

    /// Cull all occupied spatial blocks and chunks against up to 32 simultaneous views,
    /// returning `(chunk_id, active_view_mask)` work items for downstream GPU cluster/instance culls.
    pub fn cull_multi_view(&self, views: &[CullViewFrustum]) -> Vec<CullWorkItem> {
        if views.is_empty() || self.blocks.is_empty() {
            return Vec::new();
        }
        let active_views = &views[..views.len().min(MAX_CULL_VIEWS)];
        let mut out = Vec::new();

        for block in self.blocks.values() {
            if block.coarse_mask == 0 {
                continue;
            }
            let mut block_mask = 0u32;
            for view in active_views {
                if view.intersects_aabb(block.bounds_min, block.bounds_max) {
                    block_mask |= view.view_mask_bit;
                }
            }
            if block_mask == 0 {
                continue;
            }
            for &cid in &block.chunk_ids {
                let Some(chunk) = self.chunks[cid as usize].as_ref() else {
                    continue;
                };
                if chunk.instances.is_empty() || (block.coarse_mask & chunk.coarse_cell_mask) == 0 {
                    continue;
                }
                let mut chunk_mask = 0u32;
                for view in active_views {
                    if (block_mask & view.view_mask_bit) != 0
                        && view.intersects_aabb(chunk.bounds_min, chunk.bounds_max)
                    {
                        chunk_mask |= view.view_mask_bit;
                    }
                }
                if chunk_mask != 0 {
                    out.push(CullWorkItem {
                        chunk_id: cid,
                        active_view_mask: chunk_mask,
                        instance_count: chunk.instances.len() as u32,
                    });
                }
            }
        }
        out
    }

    /// Pack all live chunks into contiguous 20-byte `PackedChunkAttributes` for GPU upload.
    pub fn packed_chunk_attributes(&self) -> Vec<PackedChunkAttributes> {
        let mut packed = Vec::new();
        let mut offset = 0u32;
        for chunk in self.chunks.iter().flatten() {
            if chunk.instances.is_empty() {
                continue;
            }
            packed.push(chunk.pack_attributes(offset, 0));
            offset += chunk.instances.len() as u32;
        }
        packed
    }

    pub fn chunk(&self, chunk_id: u32) -> Option<&InstanceChunk> {
        self.chunks.get(chunk_id as usize).and_then(|c| c.as_ref())
    }

    pub fn stats(&self) -> SpatialCullingStats {
        let mut active_chunks = 0usize;
        let mut max_level = 0i8;
        for c in self.chunks.iter().flatten() {
            if !c.instances.is_empty() {
                active_chunks += 1;
                max_level = max_level.max(c.cell.level);
            }
        }
        SpatialCullingStats {
            total_instances: self.instance_count,
            active_chunks,
            active_blocks: self.blocks.len(),
            max_level,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spatial_levels_and_block_masks_scale_by_radius() {
        let small = SpatialCellCoord::for_sphere(Vec3::new(3.0, 1.0, 5.0), 1.5, BASE_CELL_SIZE_M);
        assert_eq!(small.level, 0);
        assert_eq!(
            small.block_coord(),
            SpatialCellCoord {
                level: 0,
                x: 0,
                y: 0,
                z: 0
            }
        );
        assert_ne!(small.coarse_sub_cell_bit(), 0);

        let huge =
            SpatialCellCoord::for_sphere(Vec3::new(100.0, 0.0, -50.0), 40.0, BASE_CELL_SIZE_M);
        // 2*40 / 8 = 10 -> ceil(log2(10)) = 4
        assert_eq!(huge.level, 4);
    }

    #[test]
    fn multi_view_culling_filters_chunks_and_tracks_relocations() {
        let mut index = SpatialHashSceneIndex::default();
        // Cluster A near origin (70 instances -> splits into 2 chunks of 64 + 6!)
        for i in 0..70u32 {
            index.upsert(i, Vec3::new(1.0 + (i % 4) as f32 * 0.5, 0.0, 2.0), 1.0);
        }
        // Cluster B far away at +500m
        for i in 100..110u32 {
            index.upsert(i, Vec3::new(500.0, 0.0, 500.0), 2.0);
        }
        let stats = index.stats();
        assert_eq!(stats.total_instances, 80);
        assert_eq!(stats.active_chunks, 3);
        assert_eq!(stats.active_blocks, 2);

        // View 0 sees origin; View 1 sees +500m; View 2 sees both.
        let views = [
            CullViewFrustum::from_aabb(Vec3::splat(-32.0), Vec3::splat(32.0), 0),
            CullViewFrustum::from_aabb(
                Vec3::new(450.0, -50.0, 450.0),
                Vec3::new(550.0, 50.0, 550.0),
                1,
            ),
            CullViewFrustum::from_aabb(Vec3::splat(-600.0), Vec3::splat(600.0), 2),
        ];
        let work = index.cull_multi_view(&views);
        assert_eq!(work.len(), 3);
        let origin_items: Vec<_> = work
            .iter()
            .filter(|w| (w.active_view_mask & 1) != 0)
            .collect();
        let far_items: Vec<_> = work
            .iter()
            .filter(|w| (w.active_view_mask & 2) != 0)
            .collect();
        assert_eq!(origin_items.len(), 2);
        assert_eq!(
            origin_items.iter().map(|w| w.instance_count).sum::<u32>(),
            70
        );
        assert_eq!(far_items.len(), 1);
        assert_eq!(far_items[0].instance_count, 10);
        assert!(work.iter().all(|w| (w.active_view_mask & 4) != 0));

        // Relocate an instance from far cluster back to origin and verify removal/re-insertion.
        index.upsert(100, Vec3::new(0.0, 0.0, 0.0), 1.0);
        assert!(index.remove(101));
        assert_eq!(index.stats().total_instances, 79);
        assert_eq!(index.packed_chunk_attributes().len(), 3);
    }

    #[test]
    fn incremental_dirty_patch_updates_match_full_rebuild() {
        let mut inc = SpatialHashSceneIndex::default();
        let mut slots: Vec<[f32; 4]> = (0..128)
            .map(|i| {
                let x = (i % 16) as f32 * 5.0;
                let z = (i / 16) as f32 * 5.0;
                [x, 2.0, z, 1.5]
            })
            .collect();
        for (s, &bs) in slots.iter().enumerate() {
            inc.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
        }
        // Apply moves + tombstone removals (`w = -1.0`) incrementally.
        for s in (0..128).step_by(3) {
            slots[s] = [0.0, 0.0, 0.0, -1.0];
            inc.remove(s as u32);
        }
        for s in (1..128).step_by(5) {
            slots[s] = [240.0 + s as f32, 8.0, -120.0, 6.0];
            let bs = slots[s];
            inc.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
        }

        let mut fresh = SpatialHashSceneIndex::default();
        for (s, &bs) in slots.iter().enumerate() {
            if bs[3] >= 0.0 {
                fresh.upsert(s as u32, Vec3::new(bs[0], bs[1], bs[2]), bs[3]);
            }
        }

        assert_eq!(inc.stats().total_instances, fresh.stats().total_instances);
        let view = CullViewFrustum::from_aabb(Vec3::new(-10.0, -10.0, -10.0), Vec3::new(90.0, 20.0, 90.0), 0);
        let collect_visible = |idx: &SpatialHashSceneIndex| -> Vec<u32> {
            let mut ids = Vec::new();
            for item in idx.cull_multi_view(&[view]) {
                ids.extend_from_slice(&idx.chunk(item.chunk_id).unwrap().instances);
            }
            ids.sort_unstable();
            ids
        };
        assert_eq!(collect_visible(&inc), collect_visible(&fresh));
    }
}
