//! Stable instance keys address a small per-frame table. Changing the size
//! of one draw no longer rewrites all the instances of the following draws.
use super::*;
use crate::layout::{VIS_DIRECT_PRIM_BITS, VIS_INDEXED_PRIM_BITS};
const _: () = assert!(GpuSceneCache::MAX_INSTANCES <= 1 << (30 - VIS_DIRECT_PRIM_BITS));
const _: () = assert!(GpuSceneCache::MAX_BATCHES <= 1 << 12);
pub(super) const GROUP_COUNT: usize = 3 * GpuSceneCache::MAX_MESHES;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum VisEncoding {
    // Reserve low slots for meshes that need 16-bit primitive IDs.
    Indexed,
    Direct,
}

impl VisEncoding {
    fn for_indices(indices: u32) -> Self {
        if indices > 3 << VIS_DIRECT_PRIM_BITS {
            Self::Indexed
        } else {
            Self::Direct
        }
    }

    fn end(self, base: u32, indices: u32, count: u32) -> Result<u32> {
        let end = u64::from(base) + u64::from(segments(indices)) * u64::from(count);
        let limit = match self {
            Self::Indexed => WIDE_SLOTS,
            Self::Direct => GpuSceneCache::MAX_INSTANCES + WIDE_SLOTS,
        };
        anyhow::ensure!(
            end <= limit as u64,
            "Vis64 needs {end} {self:?} visibility slots, capacity is {limit}"
        );
        Ok(end as u32)
    }
}

// Each wide slot names one instance and one segment of its index buffer.
// Raster still submits the whole mesh in a single indexed indirect draw.
pub(super) const WIDE_SLOTS: usize = 1 << (29 - VIS_INDEXED_PRIM_BITS);
fn segments(indices: u32) -> u32 {
    indices.div_ceil(3 << VIS_INDEXED_PRIM_BITS).max(1)
}
// The visibility address space bounds the sum written to FB_INDEXED_TRIS.
const _: () = assert!(
    ((WIDE_SLOTS as u64) << VIS_INDEXED_PRIM_BITS)
        + ((GpuSceneCache::MAX_INSTANCES as u64) << VIS_DIRECT_PRIM_BITS)
        <= u32::MAX as u64
);

impl DrawBatch {
    pub fn visible_stride(&self) -> u32 {
        segments(self.index_count)
    }
}

#[derive(Default, Clone)]
pub(super) struct IndexedBatches {
    // Dense group -> index into `entries` (`u16::MAX` = absent). Avoids O(log N) BTreeMap
    // lookups across thousands of indexed static pages every frame.
    group_to_entry: Vec<u16>,
    entries: Vec<(VisEncoding, u32, DrawBatch)>,
}
impl IndexedBatches {
    #[inline]
    pub fn add(
        &mut self,
        m: &MeshDrawInfo,
        flags: u32,
        count: u32,
        two_sided: bool,
        has_discard: bool,
    ) -> u32 {
        if m.dag.is_some() {
            return 0;
        }
        let cast = flags & INST_FLAG_CAST_SHADOW_NEAR != 0;
        let far = flags & INST_FLAG_CAST_SHADOW_FAR != 0;
        debug_assert!(!far || cast);
        let discard = has_discard || (flags >> 24) != 0;
        // Three policies per uploaded variant: no shadows, near, near+far.
        let group = m.mesh_idx * 3 + u32::from(cast) + u32::from(far);
        let g = group as usize;
        if let Some(&slot) = self.group_to_entry.get(g)
            && slot != u16::MAX
        {
            let entry = &mut self.entries[slot as usize].2;
            entry.instance_count += count;
            entry.two_sided |= two_sided;
            entry.has_discard |= discard;
            return group;
        }
        if g >= self.group_to_entry.len() {
            self.group_to_entry.resize(g + 1, u16::MAX);
        }
        let slot = self.entries.len() as u16;
        self.group_to_entry[g] = slot;
        self.entries.push((
            VisEncoding::for_indices(m.index_count),
            group,
            DrawBatch {
                batch_idx: 0,
                base_instance: 0,
                index_buffer: m.index_buffer,
                index_type: m.index_type,
                index_count: m.index_count,
                instance_count: count,
                cast_shadow: cast,
                far_shadow_caster: far,
                two_sided,
                has_discard: discard,
            },
        ));
        group
    }

    #[inline]
    pub fn mark_discard(&mut self, group: u32) {
        if let Some(&slot) = self.group_to_entry.get(group as usize)
            && slot != u16::MAX
        {
            self.entries[slot as usize].2.has_discard = true;
        }
    }
    /// Optional crossfades must fit all of their visibility slots, or none.
    pub fn fits(&self) -> bool {
        if self.entries.len() > GpuSceneCache::MAX_BATCHES {
            return false;
        }
        let mut ordered: Vec<(VisEncoding, u32, u32, u32)> = self
            .entries
            .iter()
            .map(|(enc, group, draw)| (*enc, *group, draw.index_count, draw.instance_count))
            .collect();
        ordered.sort_unstable_by_key(|&(enc, group, _, _)| (enc, group));
        ordered
            .into_iter()
            .try_fold(0u32, |base, (encoding, _, index_count, instance_count)| {
                encoding.end(base, index_count, instance_count)
            })
            .is_ok()
    }
    pub fn finish(mut self, batches: &mut Vec<DrawBatch>, table: &mut Vec<u32>) -> Result<()> {
        anyhow::ensure!(
            self.entries.len() <= GpuSceneCache::MAX_BATCHES,
            "frame needs {} traditional batches, capacity is {}",
            self.entries.len(),
            GpuSceneCache::MAX_BATCHES
        );
        self.entries
            .sort_unstable_by_key(|(encoding, group, draw)| {
                (*encoding, draw.has_discard, draw.two_sided, *group)
            });
        batches.clear();
        table.clear();
        let mut base = 0u32;
        for (encoding, group, mut draw) in self.entries {
            draw.base_instance = base;
            draw.batch_idx = batches.len() as u32;
            base = encoding.end(base, draw.index_count, draw.instance_count)?;
            let dst = group as usize;
            debug_assert!(dst < GROUP_COUNT);
            if dst >= table.len() {
                table.resize(dst + 1, 0);
            }
            table[dst] = draw.batch_idx | (draw.base_instance << 12);
            batches.push(draw);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_meshes_reserve_the_low_slots_even_in_a_large_forest() {
        let small = VisEncoding::for_indices(8192 * 3);
        let wide = VisEncoding::for_indices(8193 * 3);
        assert!(wide < small);
        assert!(
            small
                .end(0, 8192 * 3, GpuSceneCache::MAX_INSTANCES as u32)
                .is_ok()
        );
        assert!(wide.end(0, 65536 * 3, 8192).is_ok());
        assert!(wide.end(0, 65536 * 3, 8193).is_err());
        assert_eq!(wide.end(0, 65537 * 3, 1).unwrap(), 2);
        assert_eq!(wide.end(0, 66122 * 3, 4096).unwrap(), 8192);
        assert!(wide.end(1, 66122 * 3, 4096).is_err());
        assert!(wide.end(8192, u32::MAX, u32::MAX).is_err());
    }

    #[test]
    fn varying_wide_batch_counts_only_change_the_lookup_table() -> Result<()> {
        let mesh = |mesh_idx, index_count| MeshDrawInfo {
            mesh_idx,
            index_count,
            index_buffer: BufferHandle::null(),
            index_type: IndexType::Uint16,
            dag: None,
            bvh_depth: 0,
            revision: 1,
            backface_cullable: true,
        };
        let narrow = mesh(24, 36);
        let wide = mesh(8, 9000 * 3);
        let mut trial = IndexedBatches::default();
        trial.add(&wide, 0, WIDE_SLOTS as u32, false, false);
        assert!(trial.fits());
        trial.add(&wide, 0, 1, false, false);
        assert!(!trial.fits());
        let mut table = Vec::new();
        let mut batches = Vec::new();
        for n in [10, 200, 1] {
            let mut frame = IndexedBatches::default();
            let a = frame.add(&narrow, 0, 10000, false, false);
            let b = frame.add(&narrow, INST_FLAG_CAST_SHADOW_NEAR, 12, false, false);
            let c = frame.add(
                &wide,
                INST_FLAG_CAST_SHADOW_NEAR | INST_FLAG_CAST_SHADOW_FAR,
                n,
                false,
                false,
            );
            assert_eq!((a, b, c), (72, 73, 26));
            assert_eq!(frame.add(&narrow, 0, 9, false, false), a);
            frame.finish(&mut batches, &mut table)?;
            assert_eq!(table[c as usize], 0);
            assert_eq!(table[a as usize], 1 | (n << 12));
            assert_eq!(table[b as usize], 2 | ((n + 10009) << 12));
            assert_eq!(batches[1].instance_count, 10009);
        }
        Ok(())
    }
}
