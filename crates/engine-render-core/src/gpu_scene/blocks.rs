//! The GPU table stays dense. ECS holds its usual generation-checked prefix;
//! render-only blocks occupy the tail and have no entry in the entity map.
//! A shrinking prefix or a departing block only frees its own runs.
use super::*;
#[cfg(test)]
mod tests;
use crate::{
    StaticBlockStats,
    static_scene::{StaticPage, StaticRow},
};
use engine_assets::FOLIAGE_BONE_COUNT;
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
pub(super) struct Block<'a> {
    pub page: &'a Arc<StaticPage>,
    pub binding: Binding,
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
        masks: &'a crate::static_scene::handoff::Overlap,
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
            let binding = Binding {
                mesh: mesh.mesh_idx,
                material,
                revision: mesh.revision,
                group: trial.add(&mesh, flags, n),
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
            blocks.push(Block { page, binding });
        }
        if !trial.fits() {
            blocks.truncate(offset);
            return Ok(None);
        }
        for &(slot, code) in &masks.incoming {
            blocks[slot].binding.paired = masks.paired;
            blocks[slot].binding.flags |= u32::from(code) << 24;
        }
        *indexed = trial;
        Ok(Some(extra))
    }
}

const ABSENT: u32 = u32::MAX;
struct Resident {
    page: Arc<StaticPage>,
    previous: Option<Binding>,
    ranges: Vec<Range<usize>>,
    clear_motion_flag: bool,
    source: u32,
}

#[derive(Default)]
pub(super) struct Blocks {
    // Directory ids are dense and stable until a catalog reload. Keep only
    // the index per page. The large binding state belongs to the active cut.
    lookup: Vec<u32>,
    // Dedicated dense lookup table for zero-entity `FastGeoStaticCluster` pages
    // (`page.id & FAST_GEO_PAGE_BIT != 0`).
    fast_geo_lookup: Vec<u32>,
    current: Vec<Resident>,
    occupied: Vec<u8>,
    holes: Vec<Range<usize>>,
}

/// Fill gaps in order. In a stationary view each block has a single run.
/// When a large new block replaces several smaller ones it may span gaps.
fn allocate(holes: &mut Vec<Range<usize>>, mut count: usize, out: &mut Vec<Range<usize>>) {
    while count > 0 {
        let hole = holes
            .last_mut()
            .expect("GPU block allocator out of free rows");
        let take = count.min(hole.len());
        out.push(hole.start..hole.start + take);
        count -= take;
        hole.start += take;
        if hole.start == hole.end {
            holes.pop();
        }
    }
}

impl Blocks {
    #[inline]
    fn slot_mut(&mut self, page_id: u32) -> &mut u32 {
        if (page_id & crate::static_scene::FAST_GEO_PAGE_BIT) != 0 {
            let id = (page_id & !crate::static_scene::FAST_GEO_PAGE_BIT) as usize;
            if id >= self.fast_geo_lookup.len() {
                self.fast_geo_lookup.resize(id + 1, ABSENT);
            }
            &mut self.fast_geo_lookup[id]
        } else {
            let id = page_id as usize;
            if id >= self.lookup.len() {
                self.lookup.resize(id + 1, ABSENT);
            }
            &mut self.lookup[id]
        }
    }

    #[inline]
    fn set_slot(&mut self, page_id: u32, value: u32) {
        if (page_id & crate::static_scene::FAST_GEO_PAGE_BIT) != 0 {
            let id = (page_id & !crate::static_scene::FAST_GEO_PAGE_BIT) as usize;
            self.fast_geo_lookup[id] = value;
        } else {
            self.lookup[page_id as usize] = value;
        }
    }

    fn reserve(&mut self, blocks: &[Block<'_>], tail: Range<usize>) {
        let mut needs_space = false;
        for (source, b) in blocks.iter().enumerate() {
            let page = b.page;
            let current_len = self.current.len() as u32;
            let slot = self.slot_mut(page.id);
            let idx = if *slot == ABSENT {
                *slot = current_len;
                self.current.push(Resident {
                    page: Arc::clone(page),
                    previous: None,
                    ranges: Vec::new(),
                    clear_motion_flag: false,
                    source: ABSENT,
                });
                current_len as usize
            } else {
                *slot as usize
            };
            let resident = &mut self.current[idx];
            debug_assert_eq!(resident.source, ABSENT);
            resident.source = source as u32;
            // A new directory may recycle the same numeric id for different rows.
            if !Arc::ptr_eq(&resident.page, page) {
                resident.page = Arc::clone(page);
                resident.previous = None;
                resident.ranges.clear();
            } else if resident
                .ranges
                .iter()
                .any(|r| r.start < tail.start || r.end > tail.end)
            {
                resident.ranges.clear();
            }
            needs_space |= resident.ranges.is_empty();
        }

        let mut i = 0;
        while i < self.current.len() {
            if self.current[i].source == ABSENT {
                let old = self.current.swap_remove(i);
                self.set_slot(old.page.id, ABSENT);
                if let Some(moved_id) = self.current.get(i).map(|m| m.page.id) {
                    self.set_slot(moved_id, i as u32);
                }
            } else {
                i += 1;
            }
        }
        if !needs_space {
            return;
        }

        // Linear in the bounded GPU tail, even for a cut of single-row pages.
        // Existing ranges never move merely because another block changed.
        self.occupied.clear();
        self.occupied.resize(tail.len(), 0);
        for r in self.current.iter().flat_map(|b| &b.ranges) {
            self.occupied[r.start - tail.start..r.end - tail.start].fill(1);
        }
        self.holes.clear();
        let mut i = 0;
        while i < self.occupied.len() {
            if self.occupied[i] != 0 {
                i += 1;
                continue;
            }
            let start = i;
            while i < self.occupied.len() && self.occupied[i] == 0 {
                i += 1;
            }
            self.holes.push(start + tail.start..i + tail.start);
        }
        self.holes.reverse();
    }
}

pub(super) fn sync(
    cache: &mut instances::Instances,
    blocks: &[Block<'_>],
    origin: DVec3,
    force: bool,
    stats: &mut StaticBlockStats,
) {
    let tail = cache.slots.len()..cache.previous.len();
    let states = &mut cache.blocks;
    states.reserve(blocks, tail);
    for resident in &mut states.current {
        let source = std::mem::replace(&mut resident.source, ABSENT);
        let b = &blocks[source as usize];
        let page = b.page;
        let moved = resident.ranges.is_empty();
        if moved {
            allocate(&mut states.holes, page.rows.len(), &mut resident.ranges);
        }
        let binding = b.binding;
        // Complementary coverage is only generated for the same static surface.
        // Keep its camera reprojection on the first frame of the new page. The
        // depth/normal tests still reject disocclusions and changed silhouettes.
        let invalid = resident.previous.map_or(!binding.paired, |old| {
            old.revision != binding.revision || old.material != binding.material
        });
        if !moved && !force && !resident.clear_motion_flag && resident.previous == Some(binding) {
            if binding.dag {
                for run in &resident.ranges {
                    cache.dag.reuse(run.clone());
                }
            }
            stats.reused_rows += page.rows.len() as u32;
            continue;
        }
        let delta = page.origin - origin;
        for (row, (source, dst)) in page
            .rows
            .iter()
            .zip(resident.ranges.iter().cloned().flatten())
            .enumerate()
        {
            let inst = draw(page, source, row as u32, delta, binding, invalid);
            if binding.dag {
                cache.dag.add(dst as u32, &inst);
            }
            if force || cache.previous[dst] != inst {
                cache.previous[dst] = inst;
                cache.patches.push(GpuInstancePatch {
                    dst_slot: dst as u32,
                    inst,
                    ..Default::default()
                });
                stats.patched_rows += 1;
            }
        }
        resident.previous = Some(binding);
        resident.clear_motion_flag = invalid;
    }
    debug_assert!(states.holes.is_empty());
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
    GpuDrawInstance {
        model_row0: model[0],
        model_row1: model[1],
        model_row2: model[2],
        bounds_sphere: bounds,
        tint_packed: page.tint,
        mesh_idx: b.mesh,
        material_idx: b.material,
        prev_model_idx: u32::MAX,
        skin_offset,
        prev_skin_offset,
        flags_and_skin: b.flags | (count << 16),
        draw_group: b.group,
        assembly_transform_offset: 0,
        assembly_transform_count: 0,
        motion_key: key,
        motion_invalid: u32::from(invalid),
    }
}
