//! Persistent Top-Down Static Block Allocator (`[static_low_water .. capacity)`).
//!
//! Static HLOD and `FastGeoStaticCluster` pages occupy the top end of `instances_gpu_buf`,
//! completely isolated from dynamic ECS entities (`[0 .. dyn_high_water)`). Dynamic spawns
//! or despawns affect only colliding blocks. Departing ranges are tombstoned
//! before the dynamic prefix is published, then coalesced for reuse.
use super::instances::TOMBSTONE_INSTANCE;
use super::*;
#[cfg(test)]
mod tests;
use crate::StaticBlockStats;
use engine_assets::{FAST_GEO_PAGE_BIT, FOLIAGE_BONE_COUNT, StaticOverlap, StaticPage, StaticRow};
use glam::DVec3;
use std::ops::Range;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct Binding {
    pub mesh: u32,
    pub material: u32,
    pub revision: u32,
    pub group: u32,
    pub flags: u32,
    pub dag: bool,
    pub paired: bool,
    pub wind: Option<(u32, u32)>,
}

#[derive(Clone, Copy)]
pub(super) struct CachedResolve {
    pub mesh_edits: u64,
    pub material_revision: u32,
    pub mesh: MeshDrawInfo,
    pub material: u32,
    pub two_sided: bool,
    pub has_discard: bool,
}

impl CachedResolve {
    pub(super) fn valid_for(&self, mesh_edits: u64, pool: &surfaces::SurfacePool) -> bool {
        self.mesh_edits == mesh_edits
            && self.material_revision == pool.binding_revision(self.material)
    }
}

pub(super) struct Block<'a> {
    pub page: &'a Arc<StaticPage>,
    pub binding: Binding,
    pub resolved: Option<CachedResolve>,
    pub detail: Option<Box<DetailRows>>,
}

/// Sorted source indices with primary-view coverage in 1..=128.
pub(super) struct DetailRows {
    pub binding: Binding,
    pub rows: Vec<(usize, u8)>,
}

#[derive(Default)]
pub(super) struct ExtraRows {
    pub dag_rows: u32,
    pub indexed_rows: u32,
    pub depth: u32,
    pub triangles: u64,
}

impl GpuSceneCache {
    // Keep canonical shadow casters, scene queries and ray instances single
    // sided. Only the primary visibility pass needs a copy of departing pages.
    pub(super) fn stage_overlap<'a>(
        &mut self,
        masks: &'a StaticOverlap,
        blocks: &mut Vec<Block<'a>>,
        indexed: &mut batches::IndexedBatches,
        assets: &AssetRegistry,
        capacity: usize,
        wind: Option<(u32, u32)>,
    ) -> Result<Option<ExtraRows>> {
        // Do not let a teleport double the scene's GPU work or evict a real
        // instance. Never apply one side of a complementary mask in isolation.
        let rows: usize = masks.outgoing.iter().map(|(p, _)| p.rows.len()).sum();
        if rows > capacity {
            return Ok(None);
        }
        let offset = blocks.len();
        let mut trial = indexed.clone();
        let mut extra = ExtraRows::default();
        for (page, code) in &masks.outgoing {
            let Some((mesh, material)) = self.static_binding(page, assets)? else {
                blocks.truncate(offset);
                return Ok(None);
            };
            let n = page.rows.len() as u32;
            let flags = super::sync::draw_flags(false, false, page.wind) | (u32::from(*code) << 24);
            let two_sided = mesh.dag.is_none()
                && (!mesh.backface_cullable
                    || self.world.surfaces.is_double_sided(material)
                    || page.has_mirrored_rows());
            let has_discard = mesh.dag.is_none() && self.world.surfaces.is_cutout(material);
            let binding = Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: trial.add(&mesh, flags, n, two_sided, has_discard),
                flags,
                dag: mesh.dag.is_some(),
                paired: masks.paired,
                wind: if page.wind { wind } else { None },
            };
            if binding.dag {
                extra.dag_rows += n;
                extra.depth = extra.depth.max(mesh.bvh_depth);
            } else {
                extra.indexed_rows += n;
            }
            extra.triangles += u64::from(n) * u64::from(mesh.index_count / 3);
            blocks.push(Block {
                page,
                binding,
                resolved: None,
                detail: None,
            });
        }
        if !trial.fits() {
            blocks.truncate(offset);
            return Ok(None);
        }
        for &(slot, code) in &masks.incoming {
            blocks[slot].binding.paired = masks.paired;
            blocks[slot].binding.flags |= u32::from(code) << 24;
            if !blocks[slot].binding.dag && code != 0 {
                trial.mark_discard(blocks[slot].binding.group);
            }
        }
        *indexed = trial;
        Ok(Some(extra))
    }
}

const ABSENT: u32 = u32::MAX;

struct Resident {
    page: Arc<StaticPage>,
    previous: Option<Binding>,
    cached: Option<CachedResolve>,
    ranges: Vec<Range<usize>>,
    clear_motion_flag: bool,
    had_detail: bool,
    source: u32,
}

pub(super) struct Blocks {
    // Directory ids are dense and stable until a catalog reload. Keep only
    // the index per page. The large binding state belongs to the active cut.
    lookup: Vec<u32>,
    // Dedicated dense lookup table for zero-entity `FastGeoStaticCluster` pages
    // (`page.id & FAST_GEO_PAGE_BIT != 0`).
    fast_geo_lookup: Vec<u32>,
    current: Vec<Resident>,
    /// A changing close-up cut must not move the original static allocations.
    detail_ranges: Vec<Range<usize>>,
    /// Upper capacity boundary of the persistent instance buffer (`GpuSceneCache::MAX_INSTANCES`).
    capacity: usize,
    /// Bottom boundary of the top-down static region (`[static_low_water .. capacity)`).
    static_low_water: usize,
    /// Disjoint free ranges inside `[static_low_water .. capacity)`.
    free_ranges: Vec<Range<usize>>,
    free_dirty: bool,
}

impl Default for Blocks {
    fn default() -> Self {
        Self::with_capacity(GpuSceneCache::MAX_INSTANCES)
    }
}

impl Blocks {
    pub(super) fn with_capacity(capacity: usize) -> Self {
        Self {
            lookup: Vec::new(),
            fast_geo_lookup: Vec::new(),
            current: Vec::new(),
            detail_ranges: Vec::new(),
            capacity,
            static_low_water: capacity,
            free_ranges: Vec::new(),
            free_dirty: false,
        }
    }

    #[inline]
    pub(super) fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    pub(super) fn static_low_water(&self) -> usize {
        self.static_low_water
    }

    #[inline]
    fn table_index(page_id: u32) -> (bool, usize) {
        let fast_geo = (page_id & FAST_GEO_PAGE_BIT) != 0;
        let id = if fast_geo {
            page_id & !FAST_GEO_PAGE_BIT
        } else {
            page_id
        };
        (fast_geo, id as usize)
    }

    #[inline]
    pub(super) fn lookup_cached(
        &self,
        page: &Arc<StaticPage>,
        mesh_edits: u64,
        surfaces: &surfaces::SurfacePool,
    ) -> Option<(MeshDrawInfo, u32, bool, bool)> {
        let (fast_geo, id) = Self::table_index(page.id);
        let table = if fast_geo {
            &self.fast_geo_lookup
        } else {
            &self.lookup
        };
        let slot = table.get(id).copied().unwrap_or(ABSENT);
        if slot == ABSENT {
            return None;
        }
        let res = &self.current[slot as usize];
        let c = res.cached?;
        if c.valid_for(mesh_edits, surfaces) && Arc::ptr_eq(&res.page, page) {
            Some((c.mesh, c.material, c.two_sided, c.has_discard))
        } else {
            None
        }
    }

    #[inline]
    fn slot_mut(&mut self, page_id: u32) -> &mut u32 {
        let (fast_geo, id) = Self::table_index(page_id);
        let table = if fast_geo {
            &mut self.fast_geo_lookup
        } else {
            &mut self.lookup
        };
        if id >= table.len() {
            table.resize(id + 1, ABSENT);
        }
        &mut table[id]
    }

    #[inline]
    fn set_slot(&mut self, page_id: u32, value: u32) {
        let (fast_geo, id) = Self::table_index(page_id);
        let table = if fast_geo {
            &mut self.fast_geo_lookup
        } else {
            &mut self.lookup
        };
        table[id] = value;
    }

    fn coalesce_and_trim_free(&mut self) {
        if !self.free_dirty {
            return;
        }
        self.free_dirty = false;
        if self.free_ranges.is_empty() {
            return;
        }
        self.free_ranges.sort_unstable_by_key(|r| r.start);
        let mut write = 0usize;
        for read in 0..self.free_ranges.len() {
            let r = self.free_ranges[read].clone();
            if r.is_empty() {
                continue;
            }
            if write > 0 && self.free_ranges[write - 1].end == r.start {
                self.free_ranges[write - 1].end = r.end;
            } else {
                self.free_ranges[write] = r;
                write += 1;
            }
        }
        self.free_ranges.truncate(write);
        // Reclaim bottom-most free runs touching `static_low_water` back to the shared middle gap.
        let mut drop_prefix = 0usize;
        while drop_prefix < self.free_ranges.len()
            && self.free_ranges[drop_prefix].start == self.static_low_water
        {
            self.static_low_water = self.free_ranges[drop_prefix].end;
            drop_prefix += 1;
        }
        if drop_prefix > 0 {
            self.free_ranges.drain(0..drop_prefix);
        }
    }

    fn allocate_top_down(&mut self, mut count: usize, floor: usize, out: &mut Vec<Range<usize>>) {
        while count > 0 {
            // Prefer reusing existing holes in the top-down region first so `static_low_water`
            // stays as high as possible.
            if let Some(hole) = self.free_ranges.last_mut() {
                let avail = hole.len();
                let take = count.min(avail);
                let start = hole.end - take;
                out.push(start..hole.end);
                hole.end = start;
                count -= take;
                if hole.start == hole.end {
                    self.free_ranges.pop();
                }
                continue;
            }
            assert!(
                self.static_low_water >= floor + count,
                "GPU static block allocator exceeded capacity (low={}, floor={}, need={})",
                self.static_low_water,
                floor,
                count
            );
            let start = self.static_low_water - count;
            out.push(start..self.static_low_water);
            self.static_low_water = start;
            count = 0;
        }
    }

    fn release_ranges(
        free_ranges: &mut Vec<Range<usize>>,
        free_dirty: &mut bool,
        ranges: &mut Vec<Range<usize>>,
        previous: &mut [GpuDrawInstance],
        patches: &mut Vec<GpuInstancePatch>,
        patch_tracker: &mut instances::PatchTracker,
    ) {
        for r in ranges.drain(..) {
            for dst in r.clone() {
                if previous[dst] != TOMBSTONE_INSTANCE {
                    previous[dst] = TOMBSTONE_INSTANCE;
                    patch_tracker.push(patches, dst as u32, TOMBSTONE_INSTANCE);
                }
            }
            if !r.is_empty() {
                free_ranges.push(r);
                *free_dirty = true;
            }
        }
    }

    fn reserve(
        &mut self,
        blocks: &[Block<'_>],
        dyn_high_water: usize,
        previous: &mut [GpuDrawInstance],
        patches: &mut Vec<GpuInstancePatch>,
        patch_tracker: &mut instances::PatchTracker,
    ) {
        // 1. Bind incoming pages to existing or new `Resident` entries.
        let check_collision = self.static_low_water < dyn_high_water;
        let mut detail_count = 0;
        for (source, b) in blocks.iter().enumerate() {
            detail_count += b.detail.as_ref().map_or(0, |d| d.rows.len());
            let page = b.page;
            let current_len = self.current.len() as u32;
            let slot = self.slot_mut(page.id);
            let idx = if *slot == ABSENT {
                *slot = current_len;
                self.current.push(Resident {
                    page: Arc::clone(page),
                    previous: None,
                    cached: b.resolved,
                    ranges: Vec::new(),
                    clear_motion_flag: false,
                    had_detail: false,
                    source: ABSENT,
                });
                current_len as usize
            } else {
                *slot as usize
            };
            let resident = &mut self.current[idx];
            debug_assert_eq!(resident.source, ABSENT);
            resident.source = source as u32;
            if b.resolved.is_some() {
                resident.cached = b.resolved;
            }
            // A new directory may recycle the same numeric id for different rows.
            if !Arc::ptr_eq(&resident.page, page) {
                Self::release_ranges(
                    &mut self.free_ranges,
                    &mut self.free_dirty,
                    &mut resident.ranges,
                    previous,
                    patches,
                    patch_tracker,
                );
                resident.page = Arc::clone(page);
                resident.previous = None;
                resident.cached = b.resolved;
            } else if check_collision && resident.ranges.iter().any(|r| r.start < dyn_high_water) {
                // Only happens if dynamic region expanded all the way into the bottom of static
                // space; relocate just the colliding block instead of invalidating all static blocks.
                Self::release_ranges(
                    &mut self.free_ranges,
                    &mut self.free_dirty,
                    &mut resident.ranges,
                    previous,
                    patches,
                    patch_tracker,
                );
                resident.previous = None;
            }
        }

        // 2. Evict departed residents, releasing their slot ranges and emitting GPU tombstones.
        let mut i = 0;
        while i < self.current.len() {
            if self.current[i].source == ABSENT {
                let mut old = self.current.swap_remove(i);
                self.set_slot(old.page.id, ABSENT);
                if let Some(moved_id) = self.current.get(i).map(|m| m.page.id) {
                    self.set_slot(moved_id, i as u32);
                }
                Self::release_ranges(
                    &mut self.free_ranges,
                    &mut self.free_dirty,
                    &mut old.ranges,
                    previous,
                    patches,
                    patch_tracker,
                );
            } else {
                i += 1;
            }
        }

        let resize = self.detail_ranges.iter().map(Range::len).sum::<usize>() != detail_count
            || (check_collision && self.detail_ranges.iter().any(|r| r.start < dyn_high_water));
        if resize {
            Self::release_ranges(
                &mut self.free_ranges,
                &mut self.free_dirty,
                &mut self.detail_ranges,
                previous,
                patches,
                patch_tracker,
            );
        }
        self.coalesce_and_trim_free();
        if resize {
            let mut allocated = std::mem::take(&mut self.detail_ranges);
            self.allocate_top_down(detail_count, dyn_high_water, &mut allocated);
            self.detail_ranges = allocated;
        }
    }
}

pub(super) fn sync(
    cache: &mut instances::Instances,
    blocks: &[Block<'_>],
    dynamic_rows: &[(bool, GpuDrawInstance)],
    origin: DVec3,
    force: bool,
    stats: &mut StaticBlockStats,
) {
    let dyn_high_water = cache.dyn_high_water;
    cache.blocks.reserve(
        blocks,
        dyn_high_water,
        &mut cache.previous,
        &mut cache.patches,
        &mut cache.patch_tracker,
    );
    // A growing dynamic prefix may reclaim a slot released by reserve. Publish
    // its live row after the old static tombstone so the scatter has one winner.
    cache.publish_dynamic(dynamic_rows, force);
    let states = &mut cache.blocks;
    for idx in 0..states.current.len() {
        let source = std::mem::replace(&mut states.current[idx].source, ABSENT);
        let b = &blocks[source as usize];
        let page = b.page;
        let moved = states.current[idx].ranges.is_empty();
        if moved {
            let mut allocated = std::mem::take(&mut states.current[idx].ranges);
            states.allocate_top_down(page.rows.len(), dyn_high_water, &mut allocated);
            states.current[idx].ranges = allocated;
        }
        let resident = &mut states.current[idx];
        let binding = b.binding;
        // Complementary coverage is only generated for the same static surface.
        // Keep its camera reprojection on the first frame of the new page. The
        // depth/normal tests still reject disocclusions and changed silhouettes.
        let invalid = resident.previous.map_or(!binding.paired, |old| {
            old.revision != binding.revision || old.material != binding.material
        });
        let had_detail = std::mem::replace(&mut resident.had_detail, b.detail.is_some());
        if !moved
            && !force
            && !had_detail
            && b.detail.is_none()
            && resident.previous == Some(binding)
        {
            if binding.dag {
                for run in &resident.ranges {
                    cache.dag.reuse(run.clone());
                }
            }
            if resident.clear_motion_flag {
                // Only `INST_FLAG_MOTION_INVALID` clears on the frame after arrival; all other
                // fields (transforms, bounds, material, DAG key) are unchanged.
                for dst in resident.ranges.iter().cloned().flatten() {
                    let prev = &mut cache.previous[dst];
                    let cleared = prev.flags_and_skin & !INST_FLAG_MOTION_INVALID;
                    if prev.flags_and_skin != cleared {
                        prev.flags_and_skin = cleared;
                        cache
                            .patch_tracker
                            .push(&mut cache.patches, dst as u32, *prev);
                        stats.patched_rows += 1;
                    }
                }
                resident.clear_motion_flag = false;
            } else {
                stats.reused_rows += page.rows.len() as u32;
            }
            continue;
        }
        let delta = page.origin - origin;
        let mut selected = b.detail.iter().flat_map(|d| &d.rows).peekable();
        for (row, (source_row, dst)) in page
            .rows
            .iter()
            .zip(resident.ranges.iter().cloned().flatten())
            .enumerate()
        {
            let mut inst = draw(page, source_row, row as u32, delta, binding, invalid);
            if let Some(&(_, rank)) = selected.next_if(|&&(i, _)| i == row) {
                // 128 rejects every primary pixel. The source still casts shadows.
                inst.flags_and_skin |= u32::from(rank) << 24;
            }
            if binding.dag {
                cache.dag.add(dst as u32, &inst);
            }
            if force || cache.previous[dst] != inst {
                cache.previous[dst] = inst;
                cache
                    .patch_tracker
                    .push(&mut cache.patches, dst as u32, inst);
                stats.patched_rows += 1;
            }
        }
        resident.previous = Some(binding);
        resident.clear_motion_flag = invalid;
    }
    let mut slots = states.detail_ranges.iter().cloned().flatten();
    for b in blocks {
        let Some(detail) = &b.detail else { continue };
        let delta = b.page.origin - origin;
        for (&(i, rank), dst) in detail.rows.iter().zip(&mut slots) {
            let mut inst = draw(
                b.page,
                &b.page.rows[i],
                i as u32,
                delta,
                detail.binding,
                false,
            );
            if rank < 128 {
                inst.flags_and_skin |= (128 | u32::from(rank)) << 24;
            }
            cache.dag.add(dst as u32, &inst);
            if force || cache.previous[dst] != inst {
                cache.previous[dst] = inst;
                cache
                    .patch_tracker
                    .push(&mut cache.patches, dst as u32, inst);
                stats.patched_rows += 1;
            }
        }
    }
    debug_assert!(slots.next().is_none());
}

fn draw(
    page: &StaticPage,
    row: &StaticRow,
    index: u32,
    delta: DVec3,
    b: Binding,
    invalid: bool,
) -> GpuDrawInstance {
    let mut model = row.model;
    let mut bounds = row.bounds;
    for (i, offset) in delta.as_vec3().to_array().into_iter().enumerate() {
        model[i][3] += offset;
        bounds[i] += offset;
    }
    let (skin_offset, prev_skin_offset, count) = match b.wind {
        Some((base, prev)) if row.wind_offset != u32::MAX => (
            base + row.wind_offset,
            prev + row.wind_offset,
            FOLIAGE_BONE_COUNT as u32,
        ),
        _ => (u32::MAX, u32::MAX, 0),
    };
    let revision = b.revision.wrapping_mul(0x85eb_ca6b);
    let key = page.id.wrapping_mul(0x9e37_79b9) ^ index ^ revision ^ 0xa076_1d65;
    let mut flags = b.flags | if invalid { INST_FLAG_MOTION_INVALID } else { 0 };
    if count != 0 && crate::snapshot::tall_wind(row.bounds[1] - row.model[1][3]) {
        // The geometry is persistent, but the shadow must use this frame's pose.
        flags &= !INST_FLAG_VSM_STATIC_SKIN;
    }
    GpuDrawInstance {
        model_row0: model[0],
        model_row1: model[1],
        model_row2: model[2],
        bounds_sphere: bounds,
        tint_packed: page.tint,
        mesh_and_material: GpuDrawInstance::pack_mesh_and_material(b.mesh, b.material),
        prev_model_and_group: GpuDrawInstance::pack_prev_model_and_group(PREV_MODEL_NONE, b.group),
        skin_offset,
        prev_skin_offset,
        flags_and_skin: flags | (count << 16),
        assembly_slice: 0,
        motion_key: key,
    }
}
