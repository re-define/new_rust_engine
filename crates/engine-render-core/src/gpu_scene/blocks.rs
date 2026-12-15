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
    pub batch: u32,
    pub flags: u32,
    pub dag: bool,
    pub wind: Option<(u32, u32)>,
}
pub(super) struct Block<'a> {
    pub page: &'a Arc<StaticPage>,
    pub binding: Binding,
}
struct Resident {
    page: Arc<StaticPage>,
    binding: Binding,
    ranges: Vec<Range<usize>>,
    invalid: Option<bool>,
}
#[derive(Default)]
pub(super) struct Blocks {
    current: HashMap<u32, Resident>,
    next: HashMap<u32, Resident>,
    used: Vec<Range<usize>>,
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
    fn reserve(&mut self, blocks: &[Block<'_>], tail: Range<usize>) {
        self.next.clear();
        let mut needs_space = false;
        for b in blocks {
            let page = b.page;
            let old = self
                .current
                .remove(&page.id)
                .filter(|r| Arc::ptr_eq(&r.page, page));
            let mut resident = old.unwrap_or_else(|| Resident {
                page: Arc::clone(page),
                binding: b.binding,
                ranges: Vec::new(),
                invalid: None,
            });
            if !resident
                .ranges
                .iter()
                .all(|r| r.start >= tail.start && r.end <= tail.end)
            {
                resident.ranges.clear();
            }
            needs_space |= resident.ranges.is_empty();
            let replaced = self.next.insert(page.id, resident);
            debug_assert!(replaced.is_none());
        }
        self.current.clear();
        std::mem::swap(&mut self.current, &mut self.next);
        if !needs_space {
            return;
        }
        self.used.clear();
        self.used
            .extend(self.current.values().flat_map(|v| v.ranges.iter().cloned()));
        self.used.sort_unstable_by_key(|v| v.start);
        self.holes.clear();
        let mut end = tail.start;
        for r in &self.used {
            debug_assert!(end <= r.start);
            if end < r.start {
                self.holes.push(end..r.start);
            }
            end = r.end;
        }
        if end < tail.end {
            self.holes.push(end..tail.end);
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
    for b in blocks {
        let page = b.page;
        let resident = states.current.get_mut(&page.id).unwrap();
        let moved = resident.ranges.is_empty();
        if moved {
            allocate(&mut states.holes, page.rows.len(), &mut resident.ranges);
        }
        let binding = b.binding;
        let new_surface = resident.binding.revision != binding.revision
            || resident.binding.material != binding.material;
        let invalid = new_surface || resident.invalid.is_none();
        if !moved && !force && resident.invalid == Some(false) && resident.binding == binding {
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
        resident.binding = binding;
        resident.invalid = Some(invalid);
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
        batch_and_base: b.batch,
        assembly_transform_offset: 0,
        assembly_transform_count: 0,
        motion_key: key,
        motion_invalid: u32::from(invalid),
    }
}
